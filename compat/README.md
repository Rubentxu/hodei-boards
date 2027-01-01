# Compatibilidad y oráculo de Hodei Boards

Esta carpeta fija el snapshot de Backlog.md que define el comportamiento de
referencia del port y conserva la evidencia ejecutable del programa de
paridad. No es un tracker paralelo: las tareas viven en el backlog `HDB-*`
del home repo y cada superficie tiene un propietario `PAR-*`.

## Oráculo fijado

- `compat/oracle.lock`: commit `236629be15381f6c3694026854d6e53441b2280c`,
  paquete `backlog.md` 1.57.4, digest del árbol fuente
  `90aded65de7f48a820a8e004b7331cadf5101721ab661dc3890d3810527e054c`,
  runtime Bun 1.3.13 / Node v25.9.0, SO y perfil de configuración del fixture.
  El ejecutable ejecutado es el artefacto compilado con el `scripts/build.ts`
  oficial del snapshot en `lab/oracle-bin/backlog-oracle-236629be`, con su
  SHA-256 registrado. El binario precompilado `backlog.md-linux-x64@1.55.3`
  que instala npm no se usa porque no corresponde al snapshot 1.57.4.
- `compat/fixtures/minimal-project/`: proyecto mínimo adquirido y versionado
  (`backlog init --no-git --defaults`). El runner lo copia, inicializa Git
  localmente y nunca descarga nada.
- `compat/scenarios/create-view-edit.json`: escenario create → view → edit,
  canales capturados y normalizaciones declaradas.
- `compat/fixtures/{empty-project,config-roundtrip,legacy-config,legacy-project,discovery-project,invalid-config,malformed-tasks}/`
  y `compat/scenarios/par02-*.json`: casos reproducibles de PAR-02 para
  `init` con y sin Git, roundtrip de configuración con comentarios/aliases,
  migraciones, lectura legacy (CRLF, fechas antiguas, escalares de bloque
  plegados `>-` y referencias en bloque), descubrimiento de proyecto,
  validación de configuración inválida (valores de `browser_hostname` con
  etiquetas DNS, IPv4/IPv6 y corchetes, y últimas etiquetas solo numéricas que
  no forman un IPv4 válido —octales o fuera de rango—; listas flow sin cerrar; numéricos
  `max_column_width`/`default_port` inválidos o negativos; errores de
  `config set defaultPort`), tareas Markdown malformadas (sin frontmatter,
  frontmatter sin cierre, apertura no YAML y `dependencies` con mapeos o
  listas anidadas) y ausencia de Git.
- `compat/fixtures/hdb7-docs/`, `compat/fixtures/hdb7-held-doc-lock/` y
  `compat/scenarios/hdb7-doc-*.json`: casos de PAR-10 para documentos
  managed y Markdown sin ID (ciclo create/update/view/list/archive/restore/
  delete con subcarpetas, CRLF y metadata ajena), validación de rutas y
  colisiones de archivo/restauración, IDs ambiguos, contención de locks de
  documento por ID y por ruta de fichero, y resolución de un documento
  renombrado externamente bajo lock.
- `compat/fixtures/ext01-extension-task/` y
  `compat/scenarios/ext01-extension-task-preserve.json`: tarea con bloque de
  extensión `hodei:` (identidad, enlace de evidencia y planificación), campos
  desconocidos anidados, anclas/aliases y sección extra; el escenario ejecuta
  lectura y edición sobre oráculo y candidato para demostrar que el formato de
  baseline sigue siendo interoperable con el bloque presente.
- `compat/fixtures/par03-*` y `compat/scenarios/par03-*.json`: casos de
  PAR-03 para creación/edición preservadora (`unknown-metadata`), rechazo de
  anclas/merges YAML (`anchor-merge`), resolución de IDs con prefijo/ceros y
  rutas con puntos (`zero-padded`), ambigüedad fail-closed (`ambiguous`),
  contención de lock por tarea (`held-task-lock`), CRLF y symlink/modo
  (`crlf`), tarea enlazada por symlink con edición y renombrado
  (`symlink-task`), validación de argumentos/estados y observadores de
  integridad.
- `compat/fixtures/par04-*` y `compat/scenarios/par04-*.json`: casos de
  PAR-04 para edición de criterios y contenido. `par04-editorial` contiene
  una tarea rica con AC/DoD marcados, plan/notas/resumen, fence con ejemplos
  de marcadores (sin encabezado dentro del fence), menciones inline e
  indentadas, `custom_field: keep-me` y una tarea legacy con secciones sin
  sentinelas; la configuración define `definition_of_done` por defecto.
  `par04-content-edit` (41 pasos) cubre defaults/opt-out, add/check/uncheck/
  remove/replace de AC y DoD preservando checks e índices, plan/notas/resumen
  replace/append/clear, comentarios con y sin autor, errores de índice/índice
  inválido, conflictos de flags, rechazo de líneas de marcador y delimitador
  `---`, migración legacy y notas con marcadores literales/fences que se
  conservan al añadir. `par04-batch` (16 pasos) usa
  `compat/fixtures/par04-batch` (tarea normal, tarea con ancla YAML en
  `title` que provoca fallo parcial de actualización y tercera tarea) para
  lotes con éxito parcial, fallo de resolución, todos inexistentes, rechazo de
  flags por tarea o sin campo, deduplicación `03`/`3` y `01`/`1` y salida
  `--plain`. `par04-app` es la copia usada por `app record` para RA2-01.
- `compat/fixtures/hdb9-*` y `compat/scenarios/hdb9-*.json`: casos de PAR-05
  para el ciclo de vida de borradores y tareas. `hdb9-draft-lifecycle` cubre
  edición/renombrado canónico de drafts, `draft promote`, edición de la tarea
  promovida y `task demote` con reutilización de IDs y preservación de
  metadata/secciones; `hdb9-archive-lifecycle` cubre `task archive` (solo
  lectura) y `restore`; `hdb9-delete-cleanup` y `hdb9-delete-subtasks` cubren
  rechazo de borrado de tareas activas o con subtareas y limpieza de
  dependencias/referencias en tareas y drafts; `hdb9-contention-draft` y
  `hdb9-contention-task` cubren contención de locks; `hdb9-id-reuse` cubre
  reserva de IDs; `hdb9-cli-errors`, `hdb9-aliases` y `hdb9-plain-flags`
  cubren errores, alias `tasks`, salidas `--plain`/`--json` y `task complete`
  retirado.
- `compat/fixtures/hdb10-*` y `compat/scenarios/hdb10-*.json`: casos de
  PAR-11 para decisiones de proyecto y preguntas de tareas.
  `hdb10-decision-lifecycle` cubre create/edit/view/list con secciones,
  supersesión, paginación, archive/restore/delete y errores;
  `hdb10-custom-statuses` cubre `decision_statuses` configurables,
  normalización de estado y rechazo de `config set decisionStatuses`;
  `hdb10-questions` cubre ask/answer, `needsFeedback` y
  `task list --needs-feedback`; `hdb10-question-promotion` cubre promoción y
  repetición idempotente; `hdb10-promotion-recovery` cubre recuperación de un
  vínculo pendiente con UUID fijo; `hdb10-reused-ids` cubre IDs de tarea y
  decisión reutilizados; `hdb10-decision-metadata` preserva metadata de
  workspace y migra secciones legacy; `hdb10-decision-status-edge` cubre
  CRLF/BOM, estado plegado, comentarios, flow mapping y escalares en blanco;
  `hdb10-decision-corrupt` cubre una decisión sin frontmatter (fichero
  que no es YAML: entrada listada sin ID e ID reservado para que no se
  reutilice) y un fichero con bytes UTF-8 inválidos (lectura con pérdida y
  rechazo de la escritura). El escenario no ejercita un frontmatter YAML
  inválido.
- `compat/fixtures/hdb11-planning`, `compat/fixtures/hdb11-i18n`,
  `compat/fixtures/hdb11-ambiguous` y `compat/scenarios/hdb11-*.json`: casos
  de PAR-06 para planificación. `hdb11-dependencies-ready` cubre readiness con
  estado inicial, dependencias pendientes/faltantes, dependencia archivada
  terminal y abierta, ciclos, bloqueos mixtos, grafo en texto y JSON,
  subtareas, orden ordinal/prioridad/ID, filtros, ventanas y readiness sobre
  el corpus completo con lista filtrada; `hdb11-milestones` cubre el ciclo
  add/list/rename/remove/archive, alias `milestones`, due-date con
  keep/clear/set, tratamiento clear/keep/reassign de tareas, colisiones y
  errores, y la autoridad de ficheros frente a `config`; `hdb11-ordering-i18n`
  usa configuración con estados y prioridades en español;
  `hdb11-ambiguous-dependencies` compara la explicación de dependencias
  ambiguas en `task view` texto y JSON.

## Runner local

```bash
python3 compat/runner/run_compat.py oracle-selfcheck
python3 compat/runner/run_compat.py self-test
python3 compat/runner/hdb8_receipt.py --candidate-bin <ruta-al-binario>
python3 compat/runner/hdb9_receipt.py --candidate-bin <ruta-al-binario>
python3 compat/runner/hdb10_receipt.py --candidate-bin <ruta-al-binario>
python3 compat/runner/hdb11_receipt.py --candidate-bin <ruta-al-binario>
python3 compat/runner/hdb34_receipt.py
```

El runner prepara dos copias independientes del fixture, ejecuta el oráculo,
captura salida, errores, código de salida, árbol de ficheros y `git status`,
normaliza solo lo declarado, compara y clasifica en `PASS`, `FAIL`,
`BLOCKED`, `NOT_RUN` o `STALE`. Con `--candidate-bin <ruta>` ejecuta además
el binario candidato sobre una copia fresca equivalente y compara los mismos
canales; los pasos pueden declarar `cwd`, `environment` con sustitución de
`{WORKDIR}`, `channels` propios y `fixture_prepare` (`mkdir`, `write`,
`symlink`, `chmod`) para preparar estado reproducible como locks frescos o
symlinks, con o sin inicialización Git del escenario. Se niega a evaluar si el
escenario, el fixture o el ejecutable no coinciden con `compat/oracle.lock`
(`STALE`) y marca `BLOCKED` si falta el ejecutable o el fixture. Los
escenarios `par02-*` declaran `fixture_config_sha256` cuando el fixture
tiene `backlog/config.yml` y `fixture_tree_sha256` sobre todo el árbol del
fixture; alterar cualquier fichero de esos fixtures produce `STALE`. La
evidencia de la última ejecución queda en `compat/evidence/latest/` con
`receipt.json`, `comparison.json` y las capturas por paso;
`--output <dir>` permite dirigirla a otro lugar.

Además de los canales de texto, el runner observa la integridad que un
comparador de texto ordinario no ve: `raw_files` (SHA-256 de los bytes
decodificados sin universal newlines, con normalizaciones declaradas),
`symlinks`, `modes`, `locks` (entradas bajo `backlog/.locks` y
`.../backlog.md/locks`), `residue` (`.tmp`, `~`, `.~`) y
`directories`. Cada canal se compara por separado y se escribe en ficheros
`*.txt` por paso.

Los fixtures PAR-03 no son mutantes de paridad general: `par03-raw-observer-divergence`
se ejecuta con los canales `exit_code`, `stdout`, `stderr`, `files` y
`raw_files` sobre el fixture `par03-crlf` y produce un `FAIL` intencional
solo en `raw_files`, mientras el canal `files` coincide; demuestra que un
replay o comparador de texto normalizado no detecta la diferencia de bytes
que sí observa el informe de integridad. La evidencia está en
`compat/evidence/hdb-5/raw-observer-divergence.json` y el contrapunto
semántico en `par03-crlf-semantic.json` (`PASS`).

En los pasos `init` de `par02-init-git` y `par02-init-no-git` el canal
`stdout` se excluye expresamente de la comparación: se captura en la
evidencia por paso, pero no se compara ni se normaliza, porque el oráculo
imprime un resumen con ANSI y marca propia y el candidato texto plano. Los
canales comparados en esos pasos son `exit_code`, `stderr`, `files`,
`directories` y `git_status`. El resto de pasos y escenarios compara los
seis canales, incluido `stdout`.

## Arnés independiente R9-01 (HDB-308)

El kit Studio R9 (`Hodei-Boards-Studio-R9.zip`) fija una referencia de diseño
inmutable que vive **fuera** del bundle entregable: las 138 imágenes no se
empaquetan en el binario ni en este repositorio; el arnés las lee por hash
desde la copia externa del kit (`--kit`) y solo versiona sus SHA-256 en
`compat/evidence/hdb-308/reference-manifest.json`. La semilla sintética
(`semilla.json`: tablero HOD 4/3/3, panel HOD-101, tres proyectos y actor
Ilargia) se importa solo en proyectos temporales mediante operaciones CLI
admitidas (`compat/runner/hdb308_seed.py`); el mapa de IDs explícito queda en
el recibo. La corrida completa (`compat/runner/hdb308_receipt.py`) verifica
los 138 casos contra `matrices/Visual.csv` y `SHA256SUMS` (una referencia
sustituida invalida el ensayo), captura la GUI real a 1440×900, 1280×720 y
390×844 dos veces en entorno fijo, compara IDs/relaciones/criterios con CLI
tras reinicio y ejerce por separado los negativos de etiqueta solo-GUI y de
recibo falsificado. El veredicto de producto puede quedar en rojo frente a
Studio (línea base): se demuestra, no se maquilla. PipelineK ejecuta en la
etapa `r9-01` los negativos sin conexión y la verificación del recibo
versionado.

## Evidencia PAR-02 reproducible

El recibo versionado `compat/evidence/par02/receipt.json` se regenera con el
script versionado `compat/runner/par02_receipt.py`, que ejecuta todos los
escenarios `compat/scenarios/par02-*.json` contra el oráculo fijado y el
binario candidato indicado, y agrega resultado, diferencias, canales y
digests de referencia y de fixtures:

```bash
python3 compat/runner/par02_receipt.py --candidate-bin <ruta-al-binario-release>
```

El script no deja evidencia temporal en el repositorio (tampoco escribe
`__pycache__`) y devuelve exit 0 solo si todos los escenarios terminan en
`PASS`. El recibo atribuye el candidato a su `sha256`, a la salida de
`--version` (revisión embebida en el build) y al estado de Git del workspace
(`head` y `dirty`), de modo que un binario construido desde un árbol sucio no
se confunde con uno de una revisión limpia.

La autoprueba demuestra: original-contra-original `PASS`, mutantes de ID de
salida, orden, campo significativo en fichero, stderr y código de salida
`FAIL` con localización, referencia alterada `STALE`, ejecutable ausente
`BLOCKED` y ejecución omitida `NOT_RUN`.

`pipeline.kts` invoca esta validación local desde PipelineK con fixtures ya
adquiridos y sin GitHub Actions ni descargas implícitas. Los stages `compat`
y `contracts` son los de paridad; los stages `workspace-tests`,
`release-build` y `binary-identity` cubren la validación de bootstrap
(`cargo test --offline --workspace`, `cargo build --offline --release` y
`--version`/`--help` del binario release). La ejecución reproducible de
referencia y su recibo están en `compat/evidence/pipelinek/hdb-1.json`.

## Contratos Rust

`crates/hodei-boards-core/src/compat.rs` contiene los contratos puros
compartidos: identidad de escenario, vocabulario de resultado, comparador
explícito con normalizaciones declaradas y recibo de ejecución. Sus pruebas
(`cargo test --offline -p hodei-boards-core compat`) cubren el `PASS` con
ruido declarado y los `FAIL` de ID, orden, campo significativo, mensaje de
error, código de salida y `git status`, además de la referencia `STALE`.

## Inventario de superficies

El inventario versionado está en `compat/parity/`:

- `surfaces.json`: 86 nodos CLI (18 comandos top-level, aliases y 416
  opciones visibles más el comando oculto `task complete`), 10 formatos de
  salida, 91 rutas HTTP/WebSocket, 31 tools MCP observadas en runtime y 13
  variantes de workspace observadas en fuente, 5 resources MCP, 0 prompts,
  9 eventos WebSocket/SSE, 7 pantallas TUI, 12 páginas UI, 7 flujos UI y 21
  flujos. Cada entrada tiene propietario `PAR-*` y procedencia en el snapshot.
- `behaviors.json`: las 46 filas semilla `COMP-001..046` con propietarios
  `PAR-*`, tareas `HDB-*` y superficies enlazadas. Las filas semilla son
  semillas, no el denominador. Los 7 pendientes `DISCOVERED` (COMP-002,
  COMP-005, COMP-009, COMP-025, COMP-037, COMP-038, COMP-045) permanecen
  visibles en `discovered_pending`. `execution_status` y `rust_status` usan el
  vocabulario de este fichero: `NOT_RUN`/`NOT_IMPLEMENTED` cuando la conducta
  no se ha ejecutado contra el oráculo fijado ni tiene soporte en Rust;
  `PASS` cuando la conducta se ha ejecutado de forma diferencial contra el
  oráculo fijado con todos los pasos comparados iguales; y `PARTIAL_CLI`
  cuando el port Rust cubre la superficie CLI del comportamiento y las
  superficies HTTP/MCP/UI/TUI enlazadas siguen fuera de alcance. COMP-027
  (archive/restore/delete y locks de docs y decisiones) y COMP-044
  (ask/answer, `needsFeedback` y promoción idempotente) pasan a `PASS` y
  `PARTIAL_CLI` con los escenarios `hdb10-*` de este corte; el resto de filas
  conserva `NOT_RUN`/`NOT_IMPLEMENTED`. En el corte PAR-08 pasan a su estado
  real COMP-032 (`PASS`/`PASS`, con el escenario `hdb13-watch-stream` y el
  caso auditado del watch), COMP-033 (`PASS`/`PARTIAL_CLI`: las señales y el
  pipe se comparan de forma diferencial, y las superficies TUI enlazadas
  siguen fuera de alcance) y COMP-035 (`PASS`/`PARTIAL_CLI`): `task list` y
  `task view` del upstream leen solo la copia de trabajo, mientras que
  `board export` sí carga tareas cross-branch; la comparación diferencial
  cubre el mensaje de `task view` y el estado resuelto de `board export` como
  oráculo de la precedencia `most_progressed`, la identidad y el ciclo de
  vida, y `branch list --json` es una superficie nueva del port que se cubre
  con escenarios y casos auditados.
- `derived/`: salidas completas de `rust-anything analyze` y `obligations`
  sobre el snapshot fijado y `derived-index.json`, que enlaza unidades y
  familias de obligaciones con `COMP-*`, propietarios `PAR-*` y tareas
  `HDB-*`. La familia `route` tiene `count: 0` y `completeness: unknown`;
  el detector declara 21 sitios sin enumerar, entre ellos
  `src/server/index.ts:345` (servidor HTTP crudo/Bun.serve), y el inventario
  manual de `surfaces.json` cubre esas rutas. Ni `obligations` sin bloqueos
  ni un resultado N/N de capturas acreditan por sí solos paridad completa.
- `normalizations.json`: revisión contrato a contrato de las normalizaciones
  de `app record`, wildcards, orden, tolerancias y mensajes de error, con la
  evidencia de mutantes que deben producir `FAIL`.
- `tools/build_inventory.py`: generador de laboratorio que regenera el JSON
  desde el snapshot fijado y el intake; la validación local offline consume
  los JSON versionados y no ejecuta este generador.

## PAR-03: escritura preservadora, locks e identidad

- **Casos compatibles con el oráculo.** `par03-create-edit-preserve`
  (metadata desconocida, anclas/aliases preservados, secciones ajenas y
  edición no-op), `par03-anchor-merge-rejection` (rechazo antes de escribir
  con mensajes del contrato y árbol intacto), `par03-id-resolution`
  (prefijo `BACK`, ceros a 3, rutas numéricas y con puntos), `par03-ambiguous-ids`
  (fallo cerrado sin modificar ficheros), `par03-lock-contention` (lock de
  tarea retenido), `par03-validation-errors`, `par03-crlf-semantic` y
  `par03-symlink-task` (edición de estado y renombrado a través de un symlink
  fuera de `backlog/tasks`, conservando el enlace y actualizando el destino).
- **Árbol intacto en rechazos YAML (AC2).** `check_par03_roundtrip.py` compara
  el árbol completo antes y después de cada rechazo (ficheros con SHA-256,
  directorios con modo, symlinks y modos). El candidato valida las referencias
  YAML antes de adquirir el lock de tarea y debe dejar el árbol idéntico sin
  ninguna adición (tampoco `backlog/.locks`); el oráculo registra aparte su
  residuo conocido `backlog/.locks` vacío, sin presentarlo como PASS del
  candidato. El rechazo cubre anclas/aliases en campos propios, merges
  transitivos, secuencias de bloque (indentadas o al mismo nivel), secuencias de
  flujo multilínea, mapas de flujo multilínea, anclas de secuencia o alias y
  claves entre comillas con escapes o con propiedades YAML (`!!str title`,
  `&key title`, `!!merge <<`, `!<tag:yaml.org,2002:merge>`) que aportarían una
  clave propia siempre
  serializada sin campo explícito; las cabeceras con claves explícitas (`?` /
  `:`) o claves alias o
  complejas ambiguas se rechazan de forma conservadora antes de adquirir el
  lock.
- **Extensión Hodei no comparable en CLI original.** `--expected-revision`
  compara SHA-256 de los bytes releídos bajo lock; el CLI original no expone
  la opción. Se verifica por proceso en
  `crates/hodei-boards/tests/task_mutations.rs`, incluyendo cambio externo en
  metadata desconocida y la precedencia de la contención sobre la revisión.
- **Fencing de escritura y liberación segura (AC4).** La escritura de
  ficheros existentes reemplaza con `renameat2(RENAME_EXCHANGE)`: antes valida
  propiedad del lock e igualdad SHA-256 con la preimagen; tras el intercambio
  el contenido desplazado queda en el temporal y solo confirma si conserva el
  SHA-256 de la preimagen y el lock sigue siendo propio; si no, restaura con
  otro intercambio atómico y devuelve `TaskChanged`/contención, preservando el
  contenido desplazado en un fichero `.conflict` si el rollback no se pudiera
  completar. La liberación del lock captura el directorio con un `rename`
  atómico a un tombstone validado por inodo y mtime, y restaura con
  `RENAME_NOREPLACE` cualquier lock ajeno que hubiera capturado; nunca borra un
  lock ajeno. La creación usa `create_new` y verifica el lock tras escribir,
  eliminando solo el fichero recién creado si el inodo y los bytes son los
  propios. La ventana exacta (holder suspendido tras el preflight con lock
  reclamado y actualización ajena confirmada) se reproduce
  deterministamente en tests unitarios de `locks.rs` y `mutate.rs`.
- **Interoperabilidad de locks (AC6).**
  `compat/runner/check_lock_interop.py` ejecuta el test Rust
  `crates/hodei-boards/tests/lock_interop.rs` (activado por variables de
  entorno del laboratorio) contra el ejecutable fijado y el
  `proper-lockfile` del snapshot. El recibo
  `compat/evidence/hdb-5/lock-interop.json` demuestra cuatro casos: el lock
  `backlog/.locks/task-<id>` bloquea al otro programa con el mensaje de
  contención del contrato en ambas direcciones, un lock Rust retenido 11s (más
  que `stale=10s`) sigue bloqueando al oráculo por el heartbeat de mtime, y un
  lock Rust envejecido reclamado por el oráculo deja intacta la actualización
  confirmada, sin que el holder obsoleto borre el lock del nuevo propietario y
  rechazando la edición con `expectedRevision` obsoleta. La propiedad se sigue
  por mtime e inodo del directorio (la misma convención que upstream, sin
  escribir entradas dentro para no romper su `rmdir`), con margen de frescura
  de la mitad del intervalo stale. Los movimientos de ruta usan enlace duro
  atómico sin reemplazo y la escritura final pasa por el intercambio validado.
  Limitaciones explícitas registradas en el recibo: no se declara coexistencia
  simultánea de dos escritores; Rust no reclama locks obsoletos de un proceso
  caído (el oráculo sí aplica recuperación stale sobre el directorio vacío); la
  contención cruzada del lock de creación (timeout de 30s) no se ejecuta por
  coste; el oráculo no coopera con tokens de fencing, por lo que si reclama el
  lock entre el preflight y el intercambio el contenido propio puede quedar
  visible durante el breve ciclo de dos syscalls hasta la restauración atómica
  (sin pérdida de la actualización confirmada); en una edición que además
  cambia el título con pérdida de lock concurrente el contenido confirmado se
  restaura en la ruta nueva pero la ruta puede quedar renombrada y se devuelve
  error.
- **Evidencia de tests atribuible (DoD1).** `compat/runner/check_workspace_tests.py`
  ejecuta `cargo test --offline --workspace` sobre el árbol revisado y guarda
  `compat/evidence/hdb-5/workspace-tests.json` con `workspace.head`, `dirty`
  (incluye ficheros sin seguimiento), suma de tests y resultado, más el log
  crudo en `workspace-tests.log`.
- **Roundtrip y casos bridge (AC7).** `compat/pilot/par03-bridge-cases.json`
  registra los casos de parseo/serialización aptos para bridge, la comparación
  de mensajes (ancla/merge, ambigüedad, no encontrado) y los huecos declarados
  (revisión CLI, resolución de lectura de anchors/merge que sobrescriben
  campos propios, rechazo fail-closed de anclas/alias en campos propios y de
  merges que aportan claves propias siempre serializadas, heartbeat Node y
  valores YAML no representables en JSON normalizado).
  `compat/runner/check_par03_roundtrip.py --candidate-bin <bin>` ejecuta la
  edición con ambos programas, la lectura cruzada en texto y JSON, comprueba
  la conservación de metadata desconocida/Extra Notes/CRLF y el árbol intacto
  en rechazos, y guarda `compat/evidence/hdb-5/roundtrip.json`. La divergencia
  CRLF de bytes es conocida y documentada; la lectura cruzada coincide en
  campos e IDs.
- **Divergencia de integridad (AC8).** El observador `raw_files` del runner
  detecta la diferencia de bytes CRLF que `files` (universal newlines) no
  observa; `compat/evidence/hdb-5/raw-observer-divergence.json` conserva el
  recibo con el `FAIL` esperado y las localizaciones exactas.

## PAR-04: criterios, contenido de ejecución y lotes

- **Criterios indexados y defaults.** `AcceptanceCriteriaManager` y
  `DefinitionOfDoneManager` se portan desde `structured-sections.ts`:
  `parseAllChecklistItems` prefiere la sección marcada, reindexa
  secuencialmente y conserva `[ ]`/`[x]`; `updateChecklistContent`
  reescribe la sección mutable preservando contenido ajeno y fences de otros
  marcadores, y `assertValidChecklistMarks` rechaza marcas distintas de
  espacio o `x` solo dentro de secciones gestionadas. En `task edit`, las
  operaciones de AC se aplican en orden replacement → add → remove → check →
  uncheck y las de DoD replacement → add → check → uncheck → remove, como
  upstream. En `task create`, `definition_of_done` del config añade ítems
  por defecto y `--no-dod-defaults` los omite.
- **Marcadores, fences y ejemplos (AC2).** Los sentinelas solo cuentan como
  líneas completas; las menciones inline y las líneas indentadas son texto
  literal. `assertSectionInputHasNoMarkerLines` rechaza las líneas de marcador
  de la propia sección en el valor de entrada (notas, plan, resumen o
  descripción) antes de escribir y deja el fichero intacto; los marcadores de
  otras secciones dentro de fences se aceptan y `updateStructuredSections`
  conserva las líneas en blanco y ejemplos sin convertirlos en frontera. La
  evidencia negativa y de aceptación está en `par04-content-edit` y en los
  unitarios de `crates/hodei-boards-backlog/src/structured.rs`.
- **Comentarios y secciones.** `--comment`/`--comment-author` crean
  comentarios delimitados con `created` UTC e índice consecutivo; el cuerpo y
  el autor rechazan marcadores de comentario y líneas `---`; la vista
  `--plain` y el JSON muestran `Comments` con índice, autor y fecha. Las
  fechas y autores del contrato se conservan al reescribir. Una sección
  `## Comments` sin sentinelas no se parsea (upstream tampoco) y al añadir el
  primer comentario se normaliza al formato con `<!-- COMMENTS:BEGIN -->`.
- **Lotes mixtos (AC4/AC5).** La CLI deduplica IDs equivalentes
  (`canonical_task_id`), rechaza lotes sin flag de campo o con flags por
  tarea con los mensajes del oráculo, resuelve cada ID fail-closed y aplica la
  edición tarea a tarea bajo su lock. Los éxitos se imprimen como
  `Updated task <id>`; los fallos se acumulan y se imprimen al final como
  `Failed to update <id>: <mensaje>`, con exit 1 y sin deshacer los éxitos.
  `No changes were applied.` solo aparece si no se aplicó ninguna tarea.
- **Interoperabilidad (AC6).** `compat/runner/check_hdb6_roundtrip.py`
  ejecuta las direcciones candidato → oráculo → candidato y oráculo →
  candidato → oráculo sobre `par04-editorial`, comprueba índices/checks,
  plan/notas/resumen, autor y fecha de comentarios, `custom_field: keep-me`,
  fence y menciones inline, que el segundo programa no migra marcadores y que
  las vistas `--plain`/`--json` finales coinciden. Recibo:
  `compat/evidence/hdb-6/roundtrip.json`.
- **Escenarios y tests.** `check_hdb6_scenarios.py --candidate-bin <bin>`
  ejecuta toda la suite de `compat/scenarios/*.json` y agrega
  `compat/evidence/hdb-6/scenarios.json` (el `FAIL` intencional de
  `par03-raw-observer-divergence` queda declarado). Los tests nuevos viven en
  `crates/hodei-boards-backlog/src/structured.rs` y
  `crates/hodei-boards/tests/task_content_edit.rs`;
  `check_workspace_tests.py --output compat/evidence/hdb-6/workspace-tests.json`
  ejecuta `cargo test --offline --workspace` y guarda recibo y log
  atribuidos a la revisión limpia.
- **Límites declarados.** El oráculo trata un encabezado `## Acceptance
  Criteria` completo dentro de un fence como sección editable; el candidato lo
  reproduce por paridad, y el fixture de marcadores evita esa forma para que la
  evidencia de AC2 muestre ejemplos de marcadores que no se interpretan como
  sección. `par04-batch` no ejecuta `view` sobre la tarea con ancla YAML en
  `title` porque la vista del candidato muestra el ancla (divergencia de
  parseo de anclas, fuera de PAR-04); el caso solo fuerza un fallo parcial de
  actualización. La divergencia CRLF de bytes de PAR-03 sigue vigente y ambos
  programas leen el resultado del otro con vistas iguales
  (`par03-crlf-semantic` `PASS`). El lote no es una transacción atómica
  entre tareas: cada tarea se actualiza bajo su lock y el éxito parcial es el
  contrato.

## PAR-10: gestión de documentos Markdown (HDB-7)

- **Casos compatibles con el oráculo.** `hdb7-doc-lifecycle` cubre
  `doc create` (título posicional, tipo, subcarpeta), `doc view` managed y
  file, `doc update` (título, cuerpo, tipo, tags y move), edición de ficheros
  Markdown con y sin header (incluido CRLF), paginación de `doc list`,
  `doc archive`/`restore`/`delete` con aviso de solo lectura y reserva de
  ID; `hdb7-doc-validation` cubre errores de creación/edición, traversal y
  ruta absoluta, selectores de fichero inválidos, colisiones archive/restore
  e IDs ambiguos; `hdb7-doc-locks` verifica la contención de
  `backlog/.locks/document-doc-<n>` y del lock hasheado
  `document-<sha256(file:<ruta>)>` con locks frescos preparados por
  `fixture_prepare`, y la resolución por ID de un fichero renombrado fuera
  de la CLI.
- **Evidencia reproducible.** `compat/runner/hdb7_receipt.py
  --candidate-bin <bin>` agrega los escenarios en
  `compat/evidence/hdb-7/receipt.json`. El roundtrip cruzado (Rust crea y
  edita, el oráculo lee y edita, y viceversa; frontera de archivado; fichero
  Markdown; árbol intacto en rechazos) se ejecuta con
  `compat/runner/check_hdb7_roundtrip.py --candidate-bin <bin>` y guarda
  `compat/evidence/hdb-7/roundtrip.json`. La interoperabilidad de locks de
  documento en ambas direcciones (ID estable y clave hasheada de fichero) se
  ejecuta con `compat/runner/check_document_lock_interop.py` y guarda
  `compat/evidence/hdb-7/document-lock-interop.json` y su log. Los tests del
  workspace sobre la revisión revisada quedan atribuidos en
  `compat/evidence/hdb-7/workspace-tests.json` (generado con
  `check_workspace_tests.py --output ...`).
- **Puerto de records y AC6.** `DocumentStore::from_roots` liga las reglas
  documentales a raíces explícitas; los tests de
  `crates/hodei-boards/tests/doc_mutations.rs` cubren el puerto sin
  `ProjectContext` ni inicialización de proyecto, además del lock antes de la
  resolución de ruta y la preservación CRLF/metadata ajena.
- **Límites declarados.** `doc search` se entrega en PAR-09/HDB-15; los
  textos de `--help` mantienen el estilo conciso del producto y no replican la
  ayuda de commander del oráculo; el parser YAML propio cubre los casos observados
  y las construcciones exóticas no ejercitadas pueden divergir; Rust no
  reclama locks obsoletos (fail-closed) mientras el oráculo reclaima
  directorios con más de 10s; no se declara coexistencia simultánea de dos
  escritores y el lock de creación (timeout de 30s) no se cruza entre
  implementaciones por coste.

## EXT-01: extensiones portables

- **Transporte preservador.** El bloque `hodei:` (`schemaVersion: 1`) viaja
  como frontmatter desconocido para el baseline; el oráculo lo conserva y el
  candidato lo lee/escribe con la misma mutación preservadora (locks, revisión
  y rechazo fail-closed de YAML ambiguo). El escenario
  `ext01-extension-task-preserve` y el caso de round-trip
  original→Rust→original de `compat/runner/hdb8_receipt.py` verifican que
  campos ajenos, anclas/aliases y secciones conservan sus bytes y que ambos
  programas leen el mismo documento.
- **Identidad y encarnación.** `compat/runner/hdb8_receipt.py` demuestra
  claves de ámbito distintas para dos fuentes homónimas, para dos encarnaciones
  de un ID reutilizado y para un proyecto movido (identidad y revisión
  estables), el conflicto de fuente fail-closed, el fallo cerrado cuando la
  identidad nombra otro `taskId` en export o import y la declaración explícita
  de ambigüedad cuando no hay encarnación persistida.
- **Versión desconocida y política.** Un bloque con `schemaVersion: 2` se
  preserva en crudo sin interpretarse; la redacción por política recorre el
  frontmatter ajeno anidado, el bloque crudo y las formas YAML que pueden
  llevar autoridad (escalares de bloque, colecciones flow de varias líneas y
  mapas flow dentro de secuencias), y el informe lista las rutas omitidas y las
  no representables sin que los valores secretos aparezcan en la salida. El
  import rechaza versiones no enteras, truncadas o distintas de 1, rechaza
  identificadores `schema` o `namespace` desconocidos y falla cerrado sobre
  un bloque previo desconocido o no parseable sin modificar la tarea.
- **Límites de la política de nombres.** La redacción es una **lista cerrada
  de nombres de autoridad**: se redacta un campo cuyo nombre coincide con un
  nombre listado o termina en uno de ellos en un límite de palabra
  (`auth_token`, `secret_access_key`, `x-api-key`, `ssh_key`,
  `encrypt_key`), y **quedan fuera** los nombres que no están en la lista
  (`session_id`, `auth_key`, `signing_cert`) y **el texto libre**
  (comentarios, prosa y valores de campos no nombrados), que no se
  inspecciona; una `key`, un `hash` o una `session` sueltos tampoco se
  redacan y las palabras que sólo terminan con un nombre listado (`release`,
  `reclaim`, `acclaim`) siguen siendo campos ordinarios. El import contrasta
  `account` y `sourceId` solo con los flags del comando o con la identidad
  registrada en la tarea destino, sin registro externo de cuentas; un
  documento sin bloque `namespace` se acepta, pero su versión sigue blindada
  por `schemaVersion` y por el identificador `schema`.
- **Recibo.** `python3 compat/runner/hdb8_receipt.py --candidate-bin <bin>`
  deja `compat/evidence/hdb-8/receipt.json` con el escenario y los seis casos
  (round-trip, identidad, versión desconocida, política/import, hardening de
  política, identidad, versión estricta e import sobre bloque desconocido, y
  formas YAML con secretos)
  atribuidos a la revisión, oráculo y binario candidato. Sale 0 solo si todo es
  `PASS`. Limitaciones registradas en el recibo: la omisión por política
  aplica a los documentos portables y no borra campos ajenos existentes de la
  tarea; la asignación de encarnación nueva queda fuera de esta superficie; los
  comandos `extension` son extensión Hodei y no se comparan con el oráculo;
  la política de nombres es una lista cerrada y no cubre los nombres ajenos a
  la lista ni el texto libre; el import contrasta la cuenta y la fuente solo
  con los flags o con la identidad registrada.

## PAR-05: ciclo de vida de borradores y tareas (HDB-9)

- **Casos compatibles con el oráculo.** Los diez escenarios `hdb9-*.json`
  comparan oráculo y candidato sobre fixtures `compat/fixtures/hdb9-*`:
  `hdb9-draft-lifecycle` (draft edit con preservación de metadata/secciones y
  rename canónico, `draft promote`, edición de la tarea, `task demote` con
  reutilización de IDs), `hdb9-archive-lifecycle` (archive/restore
  idempotentes y solo lectura), `hdb9-delete-cleanup` y
  `hdb9-delete-subtasks` (rechazo de activas/con subtareas y limpieza en
  tareas y drafts), `hdb9-contention-draft`/`hdb9-contention-task` (locks
  `draft-draft-<n>` y `task-task-<n>`), `hdb9-id-reuse`,
  `hdb9-cli-errors`, `hdb9-aliases` y `hdb9-plain-flags`. Los escenarios
  usan `git.init=false` porque el auto-commit Git pertenece a PAR-07.
- **Evidencia reproducible.** `python3 compat/runner/hdb9_receipt.py
  --candidate-bin <bin>` agrega los escenarios y cuatro casos adicionales en
  `compat/evidence/hdb-9/receipt.json` (esquema
  `hodei-boards/hdb9-receipt@1`): reserva de IDs y gate `filesystem_only`
  con un worktree Git local preparado con commits convencionales; fallo
  parcial de limpieza en `task delete` y en `task demote` con directorio
  `archive/tasks` sin permiso de escritura (el candidato sale con 1,
  conserva el único ejemplar válido y nombra los efectos ya aplicados); e
  inventario PAR-05 de `compat/parity/surfaces.json` (nodos, alias `tasks`,
  flags plain/JSON y errores con cobertura de escenario). Sale 0 solo si todo
  es `PASS`.
- **Pruebas propias.** `crates/hodei-boards/tests/task_lifecycle.rs` cubre
  AC1–AC6: ciclo draft→task→draft con metadata/secciones y reutilización de
  IDs, archivo/restauración byte a byte, rechazo y limpieza de borrado,
  subtareas en tasks/archives/drafts, puerto Git con worktree hermano, locks y
  fallo parcial de delete/demote, y superficies CLI/JSON/errores.
- **Límites declarados.** El auto-commit Git (PAR-07) y la reserva de IDs
  entre ramas o remotos con ausencia global de conflictos (PAR-07/PAR-08) no
  forman parte de este corte; `GitPort` lee solo worktrees locales y nombres
  de fichero. Los locks de Rust no reclaman obsoletos (HDB-5). `--help`
  mantiene el estilo conciso y no se compara. `draft view` de ID inexistente
  sale con 0 y aviso en stderr, igual que el oráculo. Ante el fallo parcial
  reproducible, el oráculo emite `EACCES` crudo (delete) o tiene éxito
  (demote) y el candidato aplica el contrato AC5 más estricto de HDB-9; ambos
  comportamientos quedan registrados en el recibo. MCP/HTTP/UI de drafts
  quedan para PAR-12/PAR-13/PAR-14.

## PAR-11: decisiones de proyecto y preguntas de tareas (HDB-10)

- **Casos compatibles con el oráculo.** Los nueve escenarios `hdb10-*.json`
  comparan oráculo y candidato sobre fixtures `compat/fixtures/hdb10-*`:
  ciclo de vida de decisiones (`create/edit/view/list/archive/restore/delete`,
  secciones con marcadores, supersesión, paginación y errores), estados
  configurables, anteriores/legacy y metadata de workspace, bordes de estado
  (CRLF/BOM, plegado, comentarios, flow mapping y escalares en blanco),
  decisiones sin frontmatter y UTF-8 inválido (`hdb10-decision-corrupt`),
  `task ask|answer|promote-answer` con `needsFeedback` y
  `task list --needs-feedback`, promoción idempotente, recuperación de
  vínculo pendiente e IDs reutilizados. `hdb10-question-promotion` excluye
  `files`/`raw_files` desde la promoción porque `answer_promotion` usa un UUID
  aleatorio no normalizable por el runner; la recuperación con UUID fijo y el
  caso controlado sí comparan esos canales.
- **Evidencia reproducible.** `python3 compat/runner/hdb10_receipt.py
  --candidate-bin <bin>` agrega los escenarios y tres casos adicionales en
  `compat/evidence/hdb-10/receipt.json` (esquema
  `hodei-boards/hdb10-receipt@1`): recuperación del estado `Promoting to:`
  con decisión publicada sin duplicados ni pérdida de ediciones frente al
  oráculo; reutilización dinámica de IDs (archivar/borrar/recrear
  `decision-1`, reutilizar `TASK-1`) sin revinculación ni procedencia
  obsoleta; e inventario PAR-11 de `compat/parity/surfaces.json` (11 nodos,
  flujo `FLOW-questions`, opciones declaradas y pasos de error con cobertura
  de escenario). Sale 0 solo si todo es `PASS`.
- **Pruebas propias.** `crates/hodei-boards/tests/decisions_questions.rs`
  cubre AC1–AC6: ciclo de vida y errores de decisiones, estados configurados
  con metadata de workspace/CRLF/legacy, ask/answer/needsFeedback/promoción
  idempotente, recuperación interrumpida y reutilización de IDs; además,
  la reescritura de un header flow-style a claves bloque, la decisión
  ilegible que conserva su hueco y reserva su ID, la lectura con pérdida y el
  rechazo de escritura de un fichero con bytes UTF-8 inválidos, el número de
  pregunta negativo, la tarea cuyo vínculo `Decision:` está corrupto (se
  responde como inexistente, igual que el oráculo) y el orden de directorio
  entre decisiones con ID duplicado; los unitarios de
  `hodei-boards-backlog` incluyen la inyección de fallo entre publicación y
  vínculo (`promotion::tests::interrupted_link_recovers_without_duplicates`).
- **Límites declarados.** El fallo inyectado entre publicación y vínculo no
  tiene punto de inyección equivalente en el oráculo: se demuestra con el test
  unitario Rust y con el estado persistido equivalente comparable; la
  resolución entre proyectos remotos de un scope workspace futuro y
  MCP/HTTP/UI/TUI quedan fuera de este corte (PAR-12/PAR-13/PAR-14/PAR-15/PAR-16); `--help`
  mantiene el estilo conciso y no se compara; los locks de decisiones y
  preguntas son fail-closed y no reclaman obsoletos (HDB-5); el parser YAML
  propio cubre los casos observados y la decisión sin frontmatter, pero
  todavía no rechaza todo lo que `js-yaml` rechaza (un frontmatter YAML
  inválido): es el gap N1 del corte, declarado como limitación en el recibo;
  construcciones exóticas no ejercitadas pueden divergir; `decision list` no
  declara filtro por estado.
## PAR-06: planificación, dependencias e hitos (HDB-11)

- **Casos compatibles con el oráculo.** Los escenarios `hdb11-*.json`
  comparan oráculo y candidato sobre fixtures `compat/fixtures/hdb11-*`:
  `hdb11-dependencies-ready` (readiness y grafo de dependencias, estados
  terminales, archivo, ciclos, subtareas, orden y ventanas de `task list`,
  errores de `--parent` y de ventana, y refresco de readiness sin recalcular
  sobre lista filtrada), `hdb11-milestones` (ciclo de vida de hitos con
  ficheros `backlog/milestones`/`archive/milestones`, alias `milestones`,
  fechas límite y tratamiento de tareas clear/keep/reassign, además de
  `config get milestones` y el rechazo de `config set milestones`),
  `hdb11-ordering-i18n` (estados y prioridades en español, orden
  prioridad/ID/ordinal, `limit` tras orden, ventana, `--count`, filtro
  difuso de milestone y errores de prioridad) y
  `hdb11-ambiguous-dependencies` (`task view` texto/JSON de una dependencia
  ambigua por ID duplicado y de bloqueos mixtos).
- **Evidencia reproducible.** `python3 compat/runner/hdb11_receipt.py
  --candidate-bin <bin>` agrega los cuatro escenarios y dos casos de
  auditoría en `compat/evidence/hdb-11/receipt.json` (esquema
  `hodei-boards/hdb11-receipt@1`): inventario PAR-06 de
  `compat/parity/surfaces.json` (nodos `milestone` y subcomandos, alias
  `milestones`, flag `--plain`, pasos de error, `FLOW-planning` y filas
  COMP-022..026 con escenarios en `PASS`) y matriz AC1–AC6 → escenarios
  diferenciales con comprobaciones estructurales de los pasos. Sale 0 solo si
  todo es `PASS`.
- **Pruebas propias.** `crates/hodei-boards/tests/planning.rs` cubre AC1–AC5:
  readiness con dependencias pendientes/faltantes/archivadas/ciclos, grafo y
  bloqueos separados, readiness sobre corpus completo con filtro, subtareas y
  orden con ventanas y errores de `--parent`, configuración no inglesa con
  prioridades, ciclo de vida de milestones con due-date y clear/keep/reassign,
  autoridad de ficheros frente a config y normalización/validación de
  due-date.
- **Escritura de hitos con fencing.** Los escritores de `backlog/milestones`
  y `archive/milestones` usan el mismo protocolo que las tareas y los
  documentos: lock de identidad del hito (`backlog/.locks/milestone-<id>`),
  preimagen SHA-256 e intercambio atómico (`renameat2(RENAME_EXCHANGE)`) para
  el fichero existente, y `create_new` con verificación de propiedad para la
  creación. Un fallo de escritura deja el fichero de hito con su contenido
  original, como el oráculo, que restaura el contenido previo cuando la
  escritura falla; el movimiento al archivo usa enlace duro sin reemplazo.
  `crates/hodei-boards/tests/milestone_fencing.rs` reproduce el fallo de
  escritura de forma determinista (límite de tamaño de fichero a cero) y
  comprueba que el registro sobrevive intacto, que el lock de identidad
  bloquea una edición concurrente y que no queda residuo de lock.
- **Límites declarados.** El filtro difuso de `--milestone` aproxima el Fuse
  del oráculo con Sellers/Levenshtein y umbral; los casos cubiertos coinciden,
  pero una puntuación extrema fuera de ellos podría divergir. El rechazo
  global de `task list` ante IDs duplicados en el corpus pertenece al
  diagnóstico PAR-19/HDB-14; readiness y el grafo sí fallan cerrado y explican
  la dependencia ambigua. Los escenarios usan `git.init=false`, de modo que
  el auto-commit Git de PAR-07/HDB-12, ya implementado en el producto, queda
  fuera del recibo de PAR-06. `--help` mantiene el estilo conciso y no se
  compara. `task edit --milestone` resuelve alias, ID y título exactos y
  conserva el valor recortado si no existe, igual que el oráculo; no aplica
  coincidencia difusa, que se usa en `task list --milestone`. Las superficies
  HTTP/MCP/UI/TUI de milestones quedan para PAR-12/PAR-13/PAR-14/PAR-15/PAR-16. El
  movimiento de un hito al archivo usa enlace duro sin reemplazo: si el
  destino ya existiera no se sobrescribe, mientras que el oráculo lo
  sobrescribe; la identidad única del ID de hito hace que ese caso no se
  produzca de forma natural y los escenarios no lo ejercitan.

## PAR-07 / HDB-12: escritura Git, worktrees y callbacks

- **Escritura con auto-commit por operación.** Con `auto_commit: true`,
  `filesystem_only: false` y un repositorio Git, cada operación commitea solo
  las rutas que tocó (más los movimientos borrador→tarea, archivo/restauración
  o limpieza de IDs vacantes) con el mensaje y staging del oráculo. El índice
  temporal, los hooks (`pre-commit`, `prepare-commit-msg`, `commit-msg`,
  `post-commit`), `commit-tree` y `update-ref` CAS replican
  `src/git/operations.ts`; `bypass_git_hooks` solo omite `pre-commit` y
  `commit-msg`, como el oráculo. El índice real conserva entradas ajenas
  (staged/untracked) y no barre estado sucio no relacionado.
- **Fallo de commit con recibo.** Cuando el commit falla tras persistir el
  cambio, la CLI devuelve salida 1 con
  `<cambio>, but committing the change failed: <razón>` y mantiene el efecto
  en disco. La creación de tarea restaura la entrada de índice solo mientras
  sigue siendo la que la creación stageó y borra el fichero solo si su
  contenido sigue siendo el creado; si un hook o un proceso ajeno lo cambió,
  lo conserva y emite `Task creation failed, and cleanup could not safely
  remove the changed file at <ruta>...`, y si el índice dejó de pertenecer a
  la operación conserva también el estado staged con `Task creation failed,
  and Backlog no longer owned the staged entry...`. Los fallos de tarea en
  edición/creación usan el envoltorio
  `Git operation 'commit task file <ruta>' failed after 3 attempts: ...`, que
  solo se emite tras tres intentos reales.
- **Edición de varias tareas.** `task edit` con varios IDs recorre las
  tareas una a una: cada una se guarda y commitea con su propio mensaje
  `Update task <id>`, los mismos reintentos y hooks, ejecuta su callback de
  estado y reporta `Updated task <id>`. Un fallo por tarea se emite como
  `Failed to update <id>: ...` sin detener las demás y la salida es 1 si
  hubo algún fallo.
- **Reintentos de staging y guardas de propiedad.** El staging de un fichero
  de tarea se intenta hasta tres veces con espera de 100 ms y 200 ms, como
  `addAndCommitTaskFile` del oráculo. Antes de cada intento se comprueba el
  hash del fichero de trabajo y la propiedad del índice: si el fichero cambió
  entre intentos la operación se aborta con `Task file changed before it
  could be committed: <ruta>` en vez de commitear contenido ajeno, y si el
  índice dejó de pertenecer a la operación no se reintenta.
- **Worktrees e IDs compartidos.** La reserva de IDs de tarea escanea los
  ficheros de `tasks`, `archive/tasks` y `completed` de los worktrees
  locales del mismo repositorio (incluidos worktrees anidados bajo el checkout
  principal) y mantiene reservados los IDs archivados. El create lock vive en
  el directorio común de Git; no se promete ausencia global de conflictos ni
  lectura entre ramas/remotos (PAR-08).
- **Callbacks `onStatusChange`.** Se ejecutan tras el commit y solo si cambió
  el estado, con entorno `TASK_ID`, `OLD_STATUS`, `NEW_STATUS` y
  `TASK_TITLE`; el override por tarea (`onStatusChange` en frontmatter)
  prevalece sobre `on_status_change` de config. Un fallo se registra en
  stderr (`Status change callback failed for <id>: ...`, más
  `Callback output: ...`) y no bloquea el cambio. El perfil interno
  `CallbackProfile::Hosted` falla cerrado sin lanzar `sh -c`.
- **Escenarios diferenciales.** `compat/scenarios/hdb12-*.json` comparan
  oráculo y candidato con `git.init=true` y el canal
  `git_observation` (commits por ref normalizados por subject/name-status,
  índice por digest de contenido normalizado, refs, worktrees y hooks):
  `hdb12-autocommit-scope` (create/edit/rename/archive/restore/demote/promote,
  documento y decisión con `PEER.txt` staged y `OTHER.txt` untracked),
  `hdb12-commit-failure` (`.git/index.lock` sobre archive/edit/create/delete,
  con recibo y efectos persistidos), `hdb12-commit-failure-changed` (hook
  `pre-commit` que modifica el fichero creado y aborta: el fichero se
  conserva y el índice se restaura), `hdb12-callbacks` (global, override,
  sin cambio de estado y fallo), `hdb12-multi-edit` (`task edit` sobre dos
  IDs con dos commits `Update task TASK-1` y `Update task TASK-2` y sus
  callbacks), `hdb12-multi-edit-failure` (`.git/index.lock` en la edición
  multi-ID: dos líneas `Failed to update` y ediciones persistidas),
  `hdb12-hooks` y `hdb12-hooks-bypass`, y `hdb12-worktree-ids` (worktree
  anidado con ID compartido).
- **Evidencia reproducible.** `python3 -B compat/runner/hdb12_receipt.py
  --candidate-bin <bin>` ejecuta los nueve escenarios y cinco casos de
  auditoría en `compat/evidence/hdb-12/receipt.json` (esquema
  `hodei-boards/hdb12-receipt@1`): `ra2_01` (alcance de índice, mensajes
  `Add document`, recibo y rollback de fallo de commit en repo efímero),
  `ra2_02` (IDs compartidos en worktree, reserva de archivados, prefijo
  configurado y callbacks global/override/fallo), `ra2_03` (carrera entre dos
  procesos concurrentes sobre el mismo repositorio efímero: dos creaciones
  commiteadas con árbol limpio, carrera sobre el mismo registro con divergencia
  explícita y modificación concurrente rechazada sin commitear contenido ajeno,
  contrastados contra el oráculo en el mismo fixture), `ra2_05` (rollback de
  creación que conserva el fichero cambiado y restaura el índice, conserva el
  índice ajeno si dejó de pertenecer a la operación, edición multi-ID con dos
  commits y mensajes por tarea y fallo de commit multi-ID con las dos líneas
  `Failed to update` y las ediciones persistidas), `ra2_04` (recibo de la
  grabación/replay de `rust-anything` con la identidad de la herramienta fijada,
  la clasificación por caso y la nota de que el replay original-contra-original
  no acredita avance Rust), inventario de COMP-011/034/036/046 y matriz
  AC1–AC8. Sale 0 solo si todo es `PASS`.
- **Pruebas propias.** `crates/hodei-boards/tests/git_write_integration.rs`
  cubre auto-commit deshabilitado por config/filesystem_only, alcance de
  índice con estado ajeno, fallo de commit con recibo y rollback, hooks y
  bypass, callbacks con override/fallo/perfil Hosted, asignación de IDs entre
  worktrees con archivados reservados, mensajes de commit de documentos,
  decisiones, drafts y renombrado, rollback de creación con fichero cambiado
  por un hook y con índice ya no propio, edición multi-ID con dos commits y
  con fallo por tarea, y dos casos de concurrencia: dos procesos simultáneos
  que commitean ambos cambios con árbol limpio, y una modificación concurrente
  del fichero que el candidato rechaza con salida distinta de cero en vez de
  commitear el contenido ajeno.
- **Grabación/replay de `rust-anything` (RA2-01).** La herramienta fijada en
  `compat/locks/rust-anything.lock` (`rust-anything` 5.2.0, commit
  `c77173a8…`, checkout de laboratorio `lab/rust-anything`) graba y reproduce
  los casos PAR-07 desde `compat/pilot/par07-app-inputs.jsonl` con
  `bun src/cli.ts`; cada caso corre en su propio repositorio Git efímero,
  creado por `seed.sh` antes de la ejecución y con el directorio de Git fuera
  del árbol comparado, de modo que la captura de archivos regulares no depende
  de objetos, refs ni índice de Git. El recibo versionado
  `compat/evidence/hdb-12/app-record-replay.json`
  (`compat/runner/hdb12_record_replay.py`) reproduce el mismo esquema que el
  recibo de HDB-6 y agrega por caso HEAD, refs, index, working tree, hooks y
  worktrees (`git_effects`), el digest y la revisión embebida del binario
  candidato, la clasificación por caso
  (`PASS`/`FAIL`/`BLOCKED`/`NOT_RUN`/`STALE`) y su
  `instrument_scope` (`proves`/`does_not_prove`). El recibo se atribuye por
  fuente: la revisión registrada debe ser un commit limpio alcanzable desde
  `HEAD`, sin cambios fuente entre esa revisión y `HEAD` en `crates`,
  `compat/runner`, `compat/scenarios`, `compat/fixtures`, `Cargo.toml`,
  `Cargo.lock`, `README.md` y `compat/README.md` (`compat/evidence`
  excluido), y el binario candidato bajo prueba debe proceder de la misma
  fuente; los SHA-256 quedan como datos observados.
  El corpus grabado se versiona en `compat/pilot/par07-recorded/` y el informe
  de la herramienta en `compat/pilot/par07-record.json`.
- **Límites declarados.** RA2-02 sigue siendo un caso auditado reproducible
  (carrera real entre procesos) y no una serie grabada y reproducida. El
  replay original-contra-original solo caracteriza al original grabado y no
  acredita avance Rust: el avance lo aporta el replay contra el candidato Rust
  construido de la misma fuente revisada (revisión limpia alcanzable desde
  `HEAD` sin cambios en las rutas fuente; el digest SHA-256 es un dato
  observado, no una igualdad). La captura de archivos regulares de
  `rust-anything` no se presenta como prueba de HEAD, refs, index, working
  tree, hooks ni worktrees: esos efectos se agregan por el canal
  `git_effects` del recibo. El canal `git_effects` se observa en una tercera
  ejecución del caso, con el mismo `seed.sh` y el mismo entorno que la
  grabación, y no en la sesión efímera del propio replay. El perfil Hosted se
  verifica en tests Rust. Las carreras entre procesos reales se cubren en el
  caso `ra2_03` (candidato y oráculo en el mismo fixture efímero), no en los
  escenarios diferenciales; los hooks que modifican el fichero y abortan el
  commit se cubren en el escenario `hdb12-commit-failure-changed` y en el
  caso grabado `par07-commit-failure`. La lectura entre
  ramas/remotos sigue sin cubrir (PAR-08); los hashes de commit se normalizan
  por subject/name-status y no se comparan blob SHAs crudos. La carrera sobre
  el mismo registro se rechaza en capas distintas (el candidato al stagear,
  con el índice de Git ocupado; el oráculo al tomar el lock de tarea): coincide
  la clase de resultado (un escritor con éxito, un rechazo explícito, un commit
  y árbol limpio), no el mensaje del rechazo.

## PAR-08 / HDB-13: ramas en vivo y watch JSON

- **Escenarios diferenciales.** `compat/scenarios/hdb13-*.json` comparan
  contra el oráculo fijado: `hdb13-watch-document` (documento JSON de
  `task list --json`, que es el primer documento del watch),
  `hdb13-watch-stream` (el propio stream de `task list --json --watch`: el
  runner lee el primer documento, termina el proceso con `SIGTERM` y con
  `SIGINT` y compara documento y código de salida, 143 y 130 en ambos lados;
  el tercer paso espera al inicio de un segundo, reescribe dos veces el título
  con el mismo tamaño y comprueba que ambos documentos se emiten dentro del
  mismo segundo), `hdb13-cross-branch-view` (una tarea que solo existe en
  otra rama: la superficie de lectura se limita a la copia de trabajo y lo
  dice, igual que upstream), `hdb13-window-invalid` (configuración con
  `active_branch_days` no numérico: la CLI no falla y las superficies de
  lectura de copia de trabajo coinciden con el oráculo) y
  `hdb13-draft-completed-isolation` (drafts, `archive/drafts` y `completed`
  en la copia de trabajo y en otra rama: `task list` y `task view` siguen
  leyendo solo la copia de trabajo y no tratan drafts ni completadas como
  tareas locales). Canales `exit_code`, `stdout`, `stderr`, `files` y
  `git_status`, con las normalizaciones honestas de ruta y marcas de tiempo.
- **Identidad, ciclo de vida y precedencia `most_progressed`.** La vista de
  ramas agrupa por identidad de ID más ruta normalizada, enlaza copias
  renombradas con la misma fecha de creación al segundo, descarta rutas
  duplicadas en una rama y elige el registro más progresado con la estrategia
  de upstream: orden de `statuses` de la configuración, copia de trabajo en
  empates, y después modificación más reciente y clave de registro. Solo se
  publican tareas activas: `archive/tasks` y `completed` se leen como ciclo
  de vida archivado, y `drafts` y `archive/drafts` se ignoran como tareas.
  Los ficheros de rama se filtran por el prefijo configurado en el nombre de
  fichero. La rama actual se excluye como fuente porque la copia de trabajo ya
  la aporta, y `active_branch_days <= 0` o un valor inválido no lee otras
  ramas. Los casos auditados `ra2_04_most_progressed_and_active_window` y
  `ra2_05_branch_lifecycle_identity_and_loader_frontier` comparan el estado y
  las identidades resueltas con la salida de `board export` del oráculo fijado.
- **Opción `check_active_branches`.** La vista de ramas respeta la opción:
  con `false` lee solo la copia de trabajo, como upstream, que no consulta
  las otras ramas; con `true` la lectura de ramas está activa. Es una
  diferencia consciente respecto del estado anterior de este corte, que
  ignoraba la opción, y queda registrada en el recibo y en el README del
  producto.
- **Casos auditados.** El recibo ejecuta además el watch como proceso real:
  documento inicial, documento por cambio, supresión de documentos sin
  cambio, cambios de igual tamaño dentro del mismo segundo, `SIGTERM` 143,
  `SIGINT` 130, pipe cerrado sin fallo, consumidor lento sin cola ilimitada,
  y vista de ramas con procedencia, solo lectura, precedencia
  `most_progressed` contra el oráculo, rama actual excluida, ventana de
  actividad, reconstrucción del índice y reconciliación.
- **Evidencia reproducible.** `python3 -B compat/runner/hdb13_receipt.py
  --candidate-bin <binario> --oracle-bin <oráculo>` deja el recibo en
  `compat/evidence/hdb-13/receipt.json` (esquema
  `hodei-boards/hdb13-receipt@1`) y sale con 0 solo si todo pasa. El caso
  `ra2_03_app_record_replay` del recibo lee el recibo del instrumento
  versionado y comprueba la atribución por fuente: extrae la revisión limpia
  embebida en `candidate.version` (la línea `--version` del binario que
  observó el instrumento), exige que sea un commit alcanzable desde `HEAD` y
  que el árbol fuente no haya cambiado entre esa revisión y `HEAD` en
  `crates/`, `compat/runner/`, `compat/scenarios/`, `compat/fixtures/`,
  `Cargo.toml`, `Cargo.lock`, `README.md` y `compat/README.md` (se excluye
  `compat/evidence/`, porque refrescar un recibo no cambia la fuente
  observada). También exige que el binario bajo prueba declare una revisión
  limpia de la misma fuente. Los dos SHA-256 del candidato (el registrado en
  el recibo del instrumento y el del binario actual) quedan en
  `observations` como datos declarados, pero no se exige su igualdad:
  `build.rs` embebe la revisión Git y el perfil de Cargo en el binario, de
  modo que cada revisión produce un digest distinto aunque el comportamiento
  no cambie.
- **Instrumento RA2-01.** `python3 -B compat/runner/hdb13_record_replay.py
  --candidate-bin <binario>` deja el recibo en
  `compat/evidence/hdb-13/app-record-replay.json` (esquema
  `hodei-boards/hdb13-app@1`), con la misma forma que los recibos de HDB-6 y
  HDB-12: identidad de la herramienta fijada, digest del candidato, replay
  original-contra-original, replay candidato-contra-oráculo, canal
  `git_effects` por caso (HEAD, refs, index, working tree, hooks y worktrees)
  y clasificación por caso. El recibo declara qué acredita el instrumento
  (la CLI finita de PAR-08) y qué no (la secuencia del stream, las señales y
  el cierre por pipe, que siguen viniendo del driver persistente del caso
  auditado). Se regenera contra el binario construido desde la fuente bajo
  prueba (`--candidate-bin`): su `workspace.head` y su `candidate.version`
  fijan la revisión observada que el runner de HDB-13 compara con `HEAD`, y
  si la fuente cambia sin refrescar el recibo la atribución falla.

## PAR-09 / HDB-15: búsqueda y filtros con ranking de Fuse

- **Comportamiento real.** La superficie `search` busca tareas, documentos y
  decisiones de la copia de trabajo con el índice compartido. El texto de
  salida agrupa por tipo (`Tasks:`, `Documents:`, `Decisions:`) y muestra
  el score invertido con tres decimales (`[score 0.945]`); el JSON publica
  `schemaVersion` 1, `kind` `search`, `results` con `type` y `data`, y
  `total`/`nextSkip` solo cuando la lista queda cortada. En texto, la
  agrupación por tipo ocurre antes de aplicar `--skip` y `--max-count`; el
  JSON conserva el orden de relevancia y publica `total`/`nextSkip` cuando
  la lista queda cortada. `task list --search` usa el mismo índice, así que
  la consulta significa lo mismo en las dos superficies.
- **Corpus.** `compat/fixtures/hdb15-search` tiene siete tareas (IDs de uno y
  dos dígitos, empate exacto de título y score entre `TASK-2` y `TASK-10`,
  dos tareas del portal, Unicode, ID abreviado y dependencia ausente), dos
  documentos (gestionado y de archivo) y dos decisiones (una de ellas del
  portal).
- **Equivalencia con Fuse.** El núcleo es un port Rust de Fuse.js v7.5.0 con
  las claves y los pesos del snapshot (`title` 0.35, `bodyText` 0.3, `id`
  0.2, `idVariants` 0.1, `dependencyIds` 0.05, `modifiedFiles` 0.15,
  normalizados a uno), `threshold` 0.35, `ignoreLocation`, `minMatchCharLength`
  1 e `includeMatches`. El texto se indexa en unidades UTF-16 porque el
  original indexa cadenas JavaScript: los rangos publicados son los mismos
  offsets. La puntuación es el producto de potencias del original, con
  `epsilon` cuando un campo coincide exacto y con la norma de campo por
  número de tokens. Los empates se resuelven por la posición en el corpus,
  como en el original: las tareas se ordenan por ID numérico
  (`sortByTaskId`/`compareTaskIds`), de modo que `TASK-2` precede a
  `TASK-10`; los documentos van por título y las decisiones por ID.
- **Procedencia y licencia.** Fuse.js se distribuye bajo Apache-2.0
  (<https://www.apache.org/licenses/LICENSE-2.0>); el aviso se conserva en
  `crates/hodei-boards-backlog/src/fuse.rs`. Del ejemplo `demo/real-world/fuse-rs`
  de rust-anything se reutiliza únicamente la forma del algoritmo Bitap y su
  scoring; no se usa el adaptador `withRust`, porque delega objetos, keys
  ponderadas e `includeMatches` al Fuse original, ni el wrapper generado, ni
  napi, ni el pool de all-cores.
- **Límites del port.** No se cubren la búsqueda extendida, la búsqueda por
  token ni el índice invertido de Fuse.js, que el snapshot no usa. La
  plegatura de diacriticos cubre el rango latino y el original pliega todas
  las marcas combinantes; la opción está desactivada en la configuración que
  usa Backlog.md. El JSON del upstream no publica score ni matches, así que
  esos valores se contrastan en la salida de texto y en los vectores del
  núcleo, no en el JSON.
- **Límites declarados en el recibo.** `workspace doc search` no se entrega
  en este corte (el port no tiene superficie de workspace); la ayuda
  `--help` mantiene el estilo conciso del producto y no reproduce el texto
  del original; la semántica `any` del matcher compartido no es observable
  por la CLI del upstream (solo se cubre con el test de Rust); el JSON del
  upstream no publica score ni matches; la plegatura de diacríticos cubre el
  rango latino; los empates se resuelven por la posición en el corpus, que es
  el orden numérico de ID de las tareas; el desempate final de IDs con las
  mismas partes numericas reproduce la colacion base con orden numerico del
  original para ASCII y el rango latino, y otros alfabetos usan el orden de
  puntos de codigo; y los enteros de ventana enormes se saturan al maximo
  representable, equivalente al original para cualquier lista real pero sin
  su redondeo de coma flotante en valores gigantes intermedios.
- **Escenarios diferenciales.** `compat/scenarios/hdb15-*.json` comparan
  contra el oráculo fijado: `hdb15-search` (9 pasos: consulta vacía, exacta,
  con errata, Unicode, ID abreviado, ID numérico y sin coincidencia),
  `hdb15-search-filters` (10 pasos: filtro combinado, exclusión de estado,
  tipo de tarea, fichero modificado, paginación con `total`/`nextSkip`,
  contador, labels y `task list --search`), `hdb15-search-parity` (64 pasos:
  `doc search` con salida de texto y con el límite `-l` leído como `Number()`
  de JavaScript, incluidas las formas radix `0x10`, `0b11` y `0o10`, la
  frontera 1-100 y los rechazos con signo, guion bajo, dígito inválido y
  vacío, mientras `--max-count`, `--skip` y el `--limit` de `search` siguen
  estrictos, guardas de `--task-type`/`--project`,
  `--type` exacto con comas, vacío, espacios, repetidos y mayúsculas,
  rechazo de `--count` con `--json`, separador `--`, `doc search` sin
  argumento y con `-l1`/`-l=1`, `--status` con solo comas y validación de
  `task list --exclude-status` e `--assignee`) y `hdb15-search-window`
  (22 pasos: orden de corpus con IDs multi-dígito, empate real
  `TASK-2`/`TASK-10` en texto y JSON, ventana plain sobre resultados mixtos
  de tareas, documentos y decisiones con paginación y contador, y parseo de
  enteros de ventana inválidos y enormes en `search`, `task list`,
  `doc list` y `doc search`). Canales `exit_code`, `stdout`, `stderr`,
  `files` y `git_status`, con las normalizaciones honestas de ruta y marcas
  de tiempo.
- **Casos auditados.** El recibo ejecuta 6 casos:
  `ra2_01_fuse_core_without_javascript` (núcleo Bitap frente al oráculo con
  erratas, Unicode, empates reales de score y orden del corpus, ID numérico y
  orden; ejecutable nativo que funciona sin `PATH`, aviso Apache-2.0 en la
  fuente, sin dependencias de runtime JavaScript y sin el adaptador
  `withRust`), `ra2_02_label_modes_per_surface` (semántica `all` de
  `task list --labels` frente al oráculo y uso del matcher compartido),
  `ra2_03_result_kinds_and_json_contract` (tipo y procedencia de cada
  resultado, y `total`/`nextSkip` condicionales),
  `search_boundary_parity` (35 sondas de frontera y sus aserciones de
  mensaje exacto, incluidas `--type`, `--count`+`--json`, `--`, `doc search`,
  `--status ,,` y los filtros de `task list`),
  `search_order_and_plain_window_parity` (25 sondas diferenciales y 8
  aserciones sobre orden de corpus por ID numérico, empate real
  `TASK-2`/`TASK-10`, agrupación por tipo antes de la ventana plain con
  resultados mixtos, paginación por grupos y parseo de enteros de ventana) y
  `search_contract_matrix` (contratos AC1–AC9 enlazados a escenarios y casos
  existentes y en verde, límites declarados verificados).
- **Evidencia reproducible.** `python3 -B compat/runner/hdb15_receipt.py
  --candidate-bin <binario>` ejecuta 4 escenarios y 6 casos, deja el recibo
  en `compat/evidence/hdb-15/receipt.json` (esquema
  `hodei-boards/hdb15-receipt@1`) y sale con 0 solo si todo pasa.

## PAR-19 / HDB-14: diagnóstico y reparación del corpus

- **Comportamiento real.** `hodei-boards doctor [--fix] [--yes]` diagnostica el
  corpus y repara lo reparable sin perder datos. Sin `--fix` solo lee:
  informa de los mismos problemas que el oráculo y no escribe ningún fichero.
  Con `--fix --yes` renombra los ficheros de tarea duplicados que nombra la
  vista previa, reescribe su identidad en el frontmatter y mueve a la carpeta
  de archivo (creándola si el corpus no la tiene) los ficheros de tarea
  archivados que están fuera de ella. Un registro que no nombra la vista previa
  nunca se reescribe, y si el corpus cambia después de la vista previa la
  reparación no se aplica y se informa.
- **Qué detecta.** IDs de tarea duplicados (con el criterio de prioridad del
  original: en el tablero manda la tarea y, entre las archivadas, la que está
  fuera de la carpeta de archivo), tareas que dependen de sí mismas, ciclos de
  dependencias, IDs de documento y decisión duplicados, ficheros de documento
  y decisión sin `id` o ilegibles, IDs de borrador duplicados y borradores
  cuyo frontmatter no concuerda con el nombre del fichero, ficheros de tarea
  archivados fuera de la carpeta de archivo y prefijos de tarea que chocan
  con un prefijo reservado (`draft`, `doc`, `decision`).
- **Qué NO hace.** No archiva por rutina: `cleanup` exige una confirmación
  explícita (`--yes`) y sin ella cancela sin escribir nada. No reescribe el
  corpus en bloque: solo se tocan los candidatos que nombra la vista previa.
  No reescribe las referencias textuales a un ID duplicado: se listan para
  revisión humana. No repara borradores ni IDs de documento o decisión: sus
  hallazgos son solo diagnóstico. No resuelve un prefijo reservado: no hay
  migración automática.
- **UTF-8 inválido (gap N3 traspasado).** Un fichero de tarea que no es UTF-8
  válido inutiliza el tablero. El doctor lo detecta explícitamente, no lo lee
  ni lo escribe como si fuera válido y lo reporta en `Unreadable task files`;
  el corpus falla en modo cerrado (`task list` sale con error). Es una
  divergencia deliberada: el original lee esos ficheros con sustitución
  `lossy` y sigue contando la tarea como sana, así que el caso se cubre con
  los casos auditados del candidato y no se presenta como paridad diferencial.
- **Escenarios diferenciales.** `compat/scenarios/hdb14-*.json` comparan contra
  el oráculo fijado: `hdb14-doctor-readonly` (doctor readonly dos veces: el
  corpus no cambia), `hdb14-doctor-fix` (vista previa, reparación y estado
  posterior), `hdb14-doctor-clean` (corpus sano), `hdb14-doctor-prefix`
  (prefijo migrado) y `hdb14-cleanup-cancel` (cancelación del cleanup).
  Canales `exit_code`, `stdout`, `stderr`, `files` y `git_status`, con
  las normalizaciones honestas de ruta y marcas de tiempo.
- **Casos auditados.** El recibo ejecuta además doce casos propios: doctor
  readonly sin mutación, preservación de registros no afectados, identidad
  propia tras la reparación, prefijo migrado legible, carpeta legacy movida,
  cleanup con selección, edad y política, cleanup sin confirmación, colisión
  con evidencia del candidato, contención con efectos parciales, UTF-8 inválido
  detectado y no escrito, estado terminal que no es prueba de integridad y
  handlers públicos compartidos con la CLI.
- **Límites.** La reparación de duplicados del original es transaccional y
  revierte los ficheros ya movidos cuando un candidato falla; el port aplica
  cada candidato de forma atómica e independiente y reporta los candidatos
  fallidos y los efectos parciales. El `cleanup` del original es interactivo
  (pregunta la edad y pide confirmación por terminal): la comparación
  diferencial solo puede observar la cancelación sin terminal, y la selección
  por edad y política se cubre con los casos auditados del candidato.
- **Evidencia reproducible.** `python3 -B compat/runner/hdb14_receipt.py
  --candidate-bin <binario>` deja el recibo en
  `compat/evidence/hdb-14/receipt.json` (esquema
  `hodei-boards/hdb14-receipt@1`) y sale con 0 solo si todo pasa.

## Piloto rust-anything

`compat/pilot/` conserva el piloto de `RA2-01` a `RA2-03`: entradas del
recorder, recibo con procesos y digests, casos de entrada registrados y los
replays. Para PAR-03, `par03-bridge-cases.json` registra además los casos de
parseo/serialización aptos para bridge y sus huecos, con la evidencia
ejecutable de roundtrip en `compat/evidence/hdb-5/roundtrip.json`. `app record` ejecutó `bun src/cli.ts` con el runtime Bun real del
snapshot y registró `task-create` y `task-view-seeded` (más ejemplos del
propio repo del snapshot). `app replay` sin `--build` se clasifica como
original-contra-original y no acredita avance Rust; el replay contra el
candidato Rust exacto (`hodei-boards` bootstrap, digest en el recibo)
produce `FAIL` esperado y no se presenta como paridad. Los mutantes de ID y
stderr producen `FAIL` localizado. El corpus completo grabado vive en
`lab/ra-pilot/rust/app-cases` y en `compat/pilot/recorded/` se copian los
casos de entrada y la configuración registrada.

Para PAR-04 (HDB-6, RA2-01) el registro se repitió en `lab/ra-hdb6` con las
19 entradas de `compat/pilot/par04-app-inputs.jsonl` (operaciones de checklist
e índices, replace preservando check, errores reales de índice/marcador/
delimitador, secciones replace/append/clear, comentarios con autor, migración
legacy, lote con éxito parcial, fallo de actualización, todos inexistentes,
rechazo por flag de tarea o sin campo, dedup, salida `--plain` y vistas
`--plain`/`--json`), normalizando solo timestamps
(`--normalize timestamps`). El recibo del registro y las 19 entradas
grabadas están versionados en `compat/pilot/par04-record.json` y
`compat/pilot/par04-recorded/` (incluidos los árboles `.out` de las tareas
modificadas). `compat/runner/check_hdb6_app.py --candidate-bin <bin>`
verifica que las copias versionadas coinciden con el corpus del laboratorio y
ejecuta `rust-anything app replay` de los 19 casos en dos modos:
original-contra-original (sin `--build`, no acredita Rust) y
candidato-contra-oráculo (`--build <bin>`), que compara stdout, stderr, exit
code, checks, índices y éxito parcial. El recibo
`compat/evidence/hdb-6/app-record-replay.json` registra 19/19 en ambos modos;
no se declara paridad fuera de los casos cubiertos.

Para PAR-07 (HDB-12, RA2-01) el registro se repitió en `lab/ra-hdb12` con las
6 entradas de `compat/pilot/par07-app-inputs.jsonl` (auto-commit acotado,
auto-commit desactivado, fallo de commit con el cambio ya persistido, IDs
compartidos entre worktrees, callback `on_status_change` y bypass de hooks),
con `--fresh backlog` y `--db-reset seed.sh`: cada caso corre en su propio
repositorio Git efímero, con el directorio de Git separado y fuera del árbol
comparado, y con un hook `pre-commit` que aborta solo cuando el caso lo pide.
`compat/runner/hdb12_record_replay.py` reproduce los 6 casos en los dos modos
(original-contra-original y candidato-contra-oráculo) y agrega por caso HEAD,
refs, index, working tree, hooks y worktrees en el canal `git_effects`. El
recibo `compat/evidence/hdb-12/app-record-replay.json` conserva el esquema del
recibo de HDB-6 y añade la identidad de la herramienta fijada, el digest del
candidato, la clasificación por caso y la nota de que el replay
original-contra-original no acredita avance Rust. El corpus grabado se
versiona en `compat/pilot/par07-recorded/` y el informe de la herramienta en
`compat/pilot/par07-record.json`.

Para PAR-08 (HDB-13, RA2-01) el registro se repitió en `lab/ra-hdb13` con las
2 entradas de `compat/pilot/par08-app-inputs.jsonl` (la tarea que solo existe
en otra rama, que la superficie de lectura no encuentra, y el documento JSON de
`task list --json`, que es el primer documento del watch), con `--fresh
backlog` y `--db-reset seed.sh`: cada caso corre en su propio repositorio
Git efímero, con el directorio de Git separado y fuera del árbol comparado, y
con una rama `feature` que lleva una tarea que la copia de trabajo no tiene.
`compat/runner/hdb13_record_replay.py` reproduce los 2 casos en los dos modos
(original-contra-original y candidato-contra-oráculo) y agrega por caso HEAD,
refs, index, working tree, hooks y worktrees en el canal `git_effects`. El
recibo `compat/evidence/hdb-13/app-record-replay.json` conserva la forma de
HDB-6 y HDB-12 y declara el alcance del instrumento: el `app record` graba una
CLI que termina, así que no captura la secuencia del stream de `--watch`, ni
las señales 130 y 143, ni el cierre por pipe; esa evidencia sigue viniendo del
driver persistente del caso auditado. El corpus grabado se versiona en
`compat/pilot/par08-recorded/` y el informe de la herramienta en
`compat/pilot/par08-record.json`.

## Corte local PAR-13 (2026-12-17)

- **Qué sirve.** `hodei-boards browser [--port N] [--host H]` levanta la API local
  del proyecto del directorio de trabajo: HTTP para las rutas de operación normal
  de proyecto, el bundle del frontend upstream fijado y un WebSocket de eventos en
  `GET /ws` y en la raíz `/` cuando el servidor sirve un solo proyecto (el
  cliente original abre `ws://<host>/`). El servidor es local y de un solo
  usuario. En modo single `GET /api/workspace` responde `{"mode":"single"}`.
- **Frontend y estáticos.** El bundle del oráculo fijado se embebe en
  `crates/hodei-boards/assets/web/` (`index.html`, `chunk-xptqq6s8.js`,
  `chunk-t03whq8k.css` y `favicon-nj6r3f8v.png`; el JS es el rebuild de
  HDB-58/HDB-59/HDB-60/HDB-61, el resto byte a byte el fijado)
  y se sirve con sus cabeceras exactas: `/` y rutas SPA con
  `text/html;charset=utf-8` y sin caché; cada asset con su tipo. El
  recibo diferencial compara esos bytes por SHA-256 y registra la
  divergencia del JS desde HDB-58.
- **Rutas certificadas en este corte.**
  - Inicialización y assets: `POST /api/init` (validación de nombre, prefijo,
    cuerpo vacío o JSON inválido y proyecto ya inicializado) y `GET /assets/*`
    sobre `backlog/assets` con normalización de segmentos `.`/`..` (también
    codificados) y `Content-Type` por extensión.
  - Tareas: `GET /api/tasks`, `POST /api/tasks`, `GET /api/tasks/{id}`,
    `GET /api/task/{id}`, `PUT /api/tasks/{id}`, `POST /api/tasks/{id}/archive`,
    `POST /api/tasks/{id}/demote`, `POST /api/tasks/{id}/promote-answer`,
    `POST /api/tasks/reorder` y `POST /api/tasks/move`.
  - Borradores: `GET /api/drafts` y `POST /api/drafts/{id}/promote`.
  - Configuración, estado y workspace: `GET /api/config`, `PUT /api/config`,
    `GET /api/statuses`, `GET /api/decision-statuses`, `GET /api/status`,
    `GET /api/statistics`, `GET /api/version` y `GET /api/workspace`.
  - Documentos: `GET /api/docs`, `POST /api/docs`, `GET /api/doc/{id}`,
    `GET /api/docs/{id}`, `PUT /api/docs/{id}`, `POST /api/docs/{id}/archive`,
    `POST /api/docs/{id}/open-in-editor`, `GET /api/document-files`,
    `PUT /api/document-files` y `POST /api/document-files/open-in-editor`.
  - Decisiones: `GET /api/decisions`, `POST /api/decisions`,
    `GET /api/decision/{id}`, `GET /api/decisions/{id}`, `PUT /api/decisions/{id}`,
    `POST /api/decisions/{id}/archive` y `POST /api/decisions/{id}/open-in-editor`.
  - Hitos: `GET /api/milestones`, `POST /api/milestones`,
    `GET /api/milestones/archived`, `GET|PUT|DELETE /api/milestones/{id}` y
    `POST /api/milestones/{id}/archive`.
  - Búsqueda y ficheros del proyecto: `GET /api/search`, `GET /api/project-file` y
    `POST /api/project-file/open-in-editor`.
  - Eventos: upgrade WebSocket en `GET /ws` y en `/`; mensajes `loading`,
    `loaded`, `tasks-updated`, `milestones-updated` y `config-updated`;
    `ping` responde `pong`. La primera conexión de un servidor fresco recibe
    `loading` (estado inicial), una segunda `loading` al arrancar los servicios
    y `loaded` al completarse; las conexiones y reconexiones posteriores reciben
    solo `loaded`. Un único emisor (el watcher) compara el contenido de los
    ficheros, de modo que un `touch` o una reescritura idéntica (incluido un
    `PUT /api/config` idempotente) no emiten eventos espurios y cada mutación
    local produce un solo `tasks-updated`.
- **Rutas fuera del alcance certificado (PAR-21).** `GET /api/tasks/cleanup`,
  `POST /api/tasks/cleanup/execute`, `GET /api/tasks/duplicates` y
  `POST /api/tasks/duplicates` pertenecen a la superficie de reparación. Responden
  `501` con un error explícito: nunca simulan un éxito ni un `200` vacío. El
  cliente consulta `GET /api/tasks/duplicates` al cargar y registra ese `501` sin
  afectar a la conexión ni a los flujos básicos.
- **Autenticación.** No hay. La API local no es multiusuario autenticada: no hay
  tenant, no hay credencial y no hay autorización. La frontera es la guarda de
  `Host` y `Origin`, que acepta el host configurado, la dirección a la que
  resuelve y los nombres de loopback; el puerto no se compara, de modo que un
  puerto reenviado sigue funcionando. Una solicitud con otra autoridad recibe
  `403 Forbidden`.
- **Host y resolución.** `--host` acepta una IP literal o un nombre que se resuelve
  por el resolver del sistema (se prefiere IPv4). Un nombre irresoluble falla con
  `cannot resolve host '<host>'` en vez de ignorarse en silencio.
- **Mutaciones, bloqueos y orden.**
  - Toda escritura pasa por el mismo núcleo que la CLI: bloqueos por identidad,
    bloqueo de creación y escritura atómica con preimagen SHA-256 y
    `renameat2(RENAME_EXCHANGE)`. Una revisión obsoleta (`expectedRevision`) o
    una contención de bloqueo responden `409`. La clasificación HTTP de los
    errores del núcleo es por variante tipada, no por subcadena del mensaje.
  - El create lock obsoleto (mtime de edad `>=` `stale_ms`, 10 s por defecto) se
    reclama; los bloqueos de tarea y de contenido nunca se roban. Las lecturas no
    se bloquean por un create lock retenido y la creación corre en el pool
    bloqueante, sin parar el runtime async.
  - `/api/tasks`, `/api/drafts` y las tareas de `/api/search` se ordenan por ID
    numérico de tarea. `lastModified` refleja los metadatos del content store del
    oráculo: se carga una vez con el mtime cacheado de cada tarea activa (no con
    el mtime actual tras reescribir), las reescrituras locales lo quitan solo de
    las tareas tocadas y las lecturas que refrescan el corpus local (segunda
    lista, detalle con el store ya inicializado, estadísticas y búsqueda con
    tareas) lo quitan de todas; una tarea archivada no lo lleva. La carga del
    store para mutar un `PUT /api/tasks/{id}` lo inicializa antes de validar,
    así que un `PUT` fallido en frío (dependencia inexistente, revisión
    obsoleta, tarea no encontrada o archivada) hace que el siguiente detalle
    ya no lo lleve, mientras que `POST /api/tasks` nunca inicializa el store
    y un rechazo de la propia petición (`expectedRevision` vacío) tampoco.
    `crossBranch=false` omite `source` en `/api/tasks`.
  - Los números de `score` en `/api/search` se serializan con el formato de
    `JSON.stringify` (decimal en `[1e-6, 1e21)`, exponente fuera) y el orden de
    claves de `dependencyGraph.nodes` sigue al oráculo (los nodos resueltos
    listan `completed` antes de las profundidades; los no resueltos después).
  - Contrato de mutaciones: `POST /api/tasks` no inicializa el content store y
    su respuesta omite `lastModified`; `PUT /api/tasks/{id}` mapea los campos del
    núcleo (`title`, `description`, `status`, `priority`, `type`, `project`,
    `milestone`, `labels`, `assignee`, `dependencies`, `references`,
    `modifiedFiles`, `implementationPlan`, `implementationNotes`,
    `finalSummary`, `acceptanceCriteriaItems` con `checked` explícito,
    `definitionOfDoneAdd`, `definitionOfDoneRemove/Check/Uncheck`,
    `commentsAppend`/`commentAuthor`, `askQuestion`/`answerQuestion`, `dueDate`
    y `expectedRevision`), devuelve el `lastModified` cacheado cuando la tarea lo
    conservaba antes de mutar y un cuerpo `[]` es un no-op `200`; `POST /api/tasks`
    mapea `acceptanceCriteriaItems`, `definitionOfDoneAdd` y
    `disableDefinitionOfDoneDefaults`. Los índices DoD admiten signo y un índice
    inexistente como `-1` responde `400` con el mensaje del oráculo; un cuerpo
    nulo o JSON inválido en `PUT/POST /api/tasks` responde `500` `text/plain`
    `Internal Server Error`, y un método no soportado en una ruta conocida
    responde `404 Not Found`. `GET /api/tasks` valida `priority` y
    `excludeStatus`, conserva repetidos por parámetro y resuelve `parent`;
    `GET /api/search` conserva `type`/`types` repetidos e ignora inválidos si
    queda alguno válido. `promote-answer` devuelve la decisión completa más `sourceQuestion` y
    `promotionId` (con `path`); archivar un hito devuelve el hito completo y
    `404 {"error":"Milestone not found"}` si no existe; `DELETE` sin cuerpo se
    acepta, un `taskHandling` inválido se rechaza y `clear` limpia las tareas;
    `create/put/archive` de hitos validan `dueDate` con los mensajes del oráculo
    y los duplicados por alias de título/ID con
    `"A milestone with this title or ID already exists"`; una revisión obsoleta
    responde `409` con `"code":"TASK_CHANGED"`; las decisiones rechazan campos
    desconocidos; `move` ordena la columna destino por `ordinal` (empate por ID)
    y no por ID lexicográfico; `PUT` de tareas rechaza título vacío y las
    actualizaciones de documentos exigen al menos un campo
    (`"Provide at least one document field to update."`).
- **Alcance de `project-file` y `open-in-editor`.** `GET /api/project-file`
  canonicaliza la ruta y la mantiene dentro de la raíz del proyecto: un enlace
  simbólico cuyo destino sale del proyecto o una ruta absoluta ajena responde
  `403` con `{"error":"<ruta pedida> is outside the project folder."}` sin
  revelar el destino; una ruta inexistente o un symlink roto responde `404` con
  `{"error":"<ruta pedida> is not in this checkout."}`; una carpeta responde
  `422`; una ruta vacía o inválida `400`. Una ruta relativa que normaliza
  dentro del proyecto (`backlog/../backlog/config.yml`) se sirve `200`.
  Una ruta que canonicaliza a la raíz del proyecto (`.`) responde `403`. Los
  query se leen con el primer valor de `URLSearchParams.get`. `open-in-editor`
  valida la misma frontera y la ruta del proyecto, y además elige el editor por
  `EDITOR` del entorno y luego por la configuración del proyecto: un editor de
  terminal (`nano`), un editor no instalado o un proceso que falla al salir
  responden `422` con el mensaje del oráculo y la ruta del proyecto; un editor
  que se lanza correctamente responde `{"success":true}` lanzando el proceso
  separado, sin la forma `opened:false`.
- **Límites (RA2-01 y RA2-02).**
  - RA2-01: el REST finito se caracteriza con `rust-anything app record --http` y
    replay dirigido al candidato (`compat/runner/hdb16_record_replay.py`, 56
    rutas REST): arranque real `browser --port {port} --host 127.0.0.1`
    (`--no-open` en el oráculo), puerto libre por `PORT`/`{port}`, readiness con
    `GET /api/status` (ruta real; no se inventa `health`) y única normalización
    declarada `version=[0-9]+\.[0-9]+\.[0-9]+` sobre `/api/version`; estado,
    errores y resto del cuerpo se comparan byte a byte. El corpus grabado es
    reubicable: `compat/pilot/par13-recorded/` guarda las rutas del laboratorio
    como `<LAB>`, `<ORACLE>` y `<WORKSPACE>` y el runner las materializa antes
    de reproducir; una segunda reproducción en un laboratorio temporal distinto
    acredita que no depende de la ruta original. El recibo diferencial
    `compat/runner/hdb16_receipt.py` (esquema `hodei-boards/hdb16-receipt@3`)
    compara cuerpo JSON canónico completo, estado y `Content-Type` de 78 rutas
    GET, de 184 peticiones diferenciales de inicialización, assets y mutaciones
    (tareas, borradores, hitos, decisiones, documentos y ficheros) y de 8 casos
    de `open-in-editor` (éxito con `EDITOR=true`, editor de terminal `nano` y
    fallo con `EDITOR=false`/editor ausente), con el árbol de ficheros del
    proyecto comparado tras cada paso y autocomprobación de que cada `revision`
    del candidato coincide con el SHA-256 del fichero referido por `filePath`;
    suma 316 casos con los 23 auditados. Los escenarios en frío comparan,
    sobre servidores recién arrancados sin lectura previa, cada camino de
    error de `PUT /api/tasks/{id}` (dependencia objeto, autodependencia,
    dependencia inexistente, revisión obsoleta `409`, no encontrada y
    archivada) y sus controles (`POST` fallido, rechazo temprano de
    `expectedRevision`, lista tras el fallo y detalle de otra tarea tras un
    `PUT` correcto) con el `lastModified` del detalle siguiente. Los casos mutantes incluyen la
    coerción `String()` de elementos no cadena en los arrays de tareas
    (`dependencies`, `labels`, `references`, `modifiedFiles`, `assignee`),
    reorder y move, con la misma validación y mensajes del oráculo; la
    configuración `definitionOfDone` sigue exigiendo cadenas estrictas. Los
    valores ya cadena se conservan verbatim, incluidas las comas internas: un
    elemento `["a,b"]` y un anidado multielemento `[["a","b"]]` (ya coercionado
    a su forma `String()`) persisten como un solo valor `"a,b"` en
    `labels`/`assignee`/`references`/`modifiedFiles`; `dependencies` es la
    única lista que el núcleo parte por comas, también al crear. El reparto
    por comas de la entrada de línea de comandos vive en la capa CLI, como en
    el oráculo. En el canal mutante solo se normalizan valores generados en la
    petición: timestamps dentro de diez minutos (`<TIMESTAMP>`), UUID generados
    (`<UUID>`) y el campo derivado `revision` (`<REVISION>`). Evidencia:
    `compat/evidence/hdb-16/app-record-replay.json` y
    `compat/evidence/hdb-16/receipt.json`.
  - **Mtimes deterministas del fixture.** Git no versiona los mtimes de los
    ficheros y el servidor deriva `lastModified` del mtime de cada tarea; el
    corpus grabado en `compat/pilot/par13-recorded/` se capturó con el
    instante constante `2026-12-17T13:04:26.276Z`
    (`1797512666276000000` ns). Los tres runners de HDB-16 copian
    `compat/fixtures/hdb16-populated/` a través de
    `compat/runner/hdb16_fixture.py` y estampan ese mismo instante en todas
    las entradas de la copia antes de arrancar los servidores. Así el replay,
    el recibo diferencial y el smoke de navegador producen el mismo resultado
    en cualquier checkout limpio (aunque se `touch` el fixture) sin añadir
    normalizaciones: `lastModified` se sigue comparando byte a byte.
  - RA2-02: upgrade, secuencia `loading/loading/loaded` de la primera
    conexión, `loaded` en reconexión, ping/pong, edición externa, reconexión,
    emisión única y ausencia de eventos ante `touch` o escrituras idempotentes
    tienen driver propio en `crates/hodei-boards/tests/api_local.rs`; un replay
    REST verde no cierra esos contratos.
  - AC6: `compat/runner/hdb16_browser_smoke.py` conduce Chromium headless de
    Playwright contra el servidor Rust sirviendo el bundle upstream fijado:
    carga el proyecto, crea una tarea, la edita y observa un cambio externo en
    vivo sin recargar. Evidencia:
    `compat/evidence/hdb-16/browser-smoke.json`. Acredita conexión y esos
    flujos, no toda la UX; el workspace multiproyecto (PAR-17) queda fuera.

## PAR-12 / HDB-17: servidor MCP stdio e instrucciones de agentes (2026-12-17)

El comando `hodei-boards mcp start` habla JSON-RPC 2.0 sobre `stdin` y
`stdout`, con un mensaje por línea, y expone la superficie de **proyecto** del
contrato MCP del snapshot fijado (`236629be`). La CLI añade
`instructions [guide] [--list]` y `agents --update-instructions`, con las
mismas guías y ayuda que el oráculo, y `--help` lista `mcp`, `instructions`
y `agents`.

- **Tools de proyecto (31).** `get_backlog_instructions`, la familia `task_*`,
  `milestone_*`, `definition_of_done_defaults_*`, `document_*` y `decision_*`.
  Cada una registra el mismo nombre, descripción, anotaciones y esquema que el
  oráculo, y delega en los casos de uso comunes del núcleo: los mismos
  bloqueos por identidad, el mismo bloqueo de creación y el mismo protocolo de
  escritura atómica con preimagen SHA-256 y `renameat2(RENAME_EXCHANGE)` que
  usa la CLI. La validación de dependencias (auto-referencia, dependencia
  inexistente y ciclos, con el mismo mensaje y recorrido por IDs ordenados)
  vive en el núcleo compartido, no solo en MCP.
- **Resultados y errores.** Los handlers devuelven el mismo texto y el mismo
  `structuredContent.code` que el oráculo en las familias de tareas (incluido
  `task_search` con ranking Fuse, `task_list` con readiness y filtros y la
  limpieza de referencias al degradar una tarea), documentos, hitos,
  decisiones y Definition of Done; los errores de tool usan `isError: true`
  con el código `VALIDATION_ERROR`. Los errores de protocolo usan `-32601`
  para métodos desconocidos, `-32602` con prefijo `MCP error` para tool,
  recurso o prompt inexistente, y `-32603` con el detalle de validación
  equivalente al oráculo (objeto `params` ausente, campos con tipo incorrecto
  o `arguments` que no es un registro). Un mensaje cuyo `params` no es un
  objeto se descarta en silencio, igual que el transporte del oráculo.
- **Recursos (4).** `backlog://workflow/overview`,
  `backlog://workflow/task-creation`, `backlog://workflow/task-execution` y
  `backlog://workflow/task-finalization`. `prompts/list` y
  `resources/templates/list` devuelven listas vacías, igual que el oráculo, y
  `prompts/get` responde `Prompt not found` para cualquier nombre.
- **Alcance de workspace (PAR-17).** Los tools `workspace_*` del oráculo
  **no se anuncian**: no se implementan antes que su dueño. El manifiesto
  workspace se completa en PAR-17.
- **Raíz y pin.** Un `--cwd` explícito o `BACKLOG_CWD` fija la raíz y el
  servidor nunca consulta las raíces del cliente. Sin pin, el servidor pide
  `roots/list` al cliente y sigue el proyecto que este declara; con varias
  raíces candidatas responde `InvalidParams` con el mensaje del oráculo, el
  error persiste entre peticiones y se recupera cuando el cliente vuelve a
  declarar una única raíz. Si el cliente no anuncia la capacidad `roots`, el
  servidor permanece en el proyecto de arranque o en modo fallback. Sin
  proyecto inicializado se expone `backlog://init-required` con la ruta de
  arranque entre corchetes (nombre `[launch]`, un único bloque `## Debug` y
  una línea `Resolved directory`), no se anuncia ningún tool y `tools/call`
  responde `Tool not found`.
- **stdout y cierre.** `stdout` transporta exclusivamente mensajes de
  protocolo (los diagnósticos van a `stderr` cuando se pide depuración), el
  cierre de `stdin` o de `stdout` termina el proceso con código `0`, y
  `SIGINT`, `SIGTERM`, `SIGHUP` y `SIGPIPE` también terminan con código `0`,
  como el upstream. Las notificaciones de logging del servidor se emiten en el
  mismo orden que el oráculo respecto a las notificaciones de cambio de raíz.
- **Esquemas vivos.** Los cuatro esquemas que dependen de la configuración
  (`task_create`, `task_edit`, `task_list`, `task_search`) se generan en
  ejecución desde los estados, tipos, prioridades y proyectos configurados, y
  se recalculan al cambiar de raíz y cuando la configuración del proyecto está
  rota. Los proyectos configurados se normalizan como en el oráculo
  (`getProjectValues`): recorte de espacios, descarte de vacíos y deduplicado
  insensible a mayúsculas conservando el primer caso; si no queda ningún valor,
  el campo `project` se omite del esquema. La misma lista normalizada alimenta
  la validación de valores y sus mensajes, y `config get projects`.
- **Cancelación.** `notifications/cancelled` suprime la respuesta de una
  petición canalizada antes de que se escriba y la sesión sigue atendiendo la
  siguiente petición; sin cancelación, la misma secuencia responde todas.
- **Instrucciones.** Las guías de workflow se publican como recursos y a
  través de `get_backlog_instructions`; `instructions` reproduce la salida y la
  ayuda del oráculo. `agents --update-instructions` presenta el mismo
  multiselect (`Select agent instruction files to update…`, espacio para
  marcar, flechas o `j`/`k` para moverte, enter para confirmar, escape para
  cancelar), lee las teclas igual en TTY que por pipe y escribe el nudge CLI
  (`BACKLOG.MD GUIDELINES`) en los ficheros elegidos
  (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`, `.github/copilot-instructions.md`)
  con el algoritmo del oráculo: sustituye el bloque en sitio, elimina un
  bloque MCP heredado, conserva el contenido exterior y no toca un bloque sin
  cerrar. Al confirmar imprime `Updated N agent instruction file(s): …` (o
  `No files selected for update.` sin selección); con EOF sale `0` sin
  escribir ni resumir, y fuera de un proyecto sale `1` con
  `Failed to update agent instructions`. Con `auto_commit` activo,
  stagea y commitea los ficheros escritos con el mensaje del oráculo.
  Ninguno de estos comandos inserta permisos nuevos en los datos de las
  tareas.
- **Sin API MCP HTTP.** La matriz distingue el canal **MCP stdio** de la API
  local HTTP de PAR-13: la API local no es una API MCP y no se simula desde
  campos residuales de configuración. No existe transporte MCP HTTP en este
  corte.

### Evidencia

- `compat/runner/hdb17_receipt.py` habla el protocolo contra el oráculo fijado
  y contra el candidato y compara la respuesta normalizada (rutas, UUID, marcas
  de tiempo y fechas) y el árbol de efectos en disco por llamada:
  - sesión principal: `initialize`, `tools/list` completo y con el workspace
    ausente, `resources/list`, `resources/read` de cada guía, `prompts/list`,
    `resources/templates/list`, errores de método, validación, URI y tool,
    petición con `params` no objeto ignorada y cierre de `stdin`/`stdout` con
    solo protocolo en `stdout`;
  - secuencias reales `TASK_CALLS` (54 llamadas: tareas, búsqueda, edición,
    dependencias y ciclos, borradores y errores) y `RECORD_CALLS` (43
    llamadas: documentos, decisiones, preguntas, hitos y Definition of Done),
    cada una con su respuesta y su árbol de ficheros;
  - escenarios de raíces: cliente sin capacidad, raíces vacías iniciales,
    cambio de proyecto, raíces múltiples con error persistente y recuperación,
    pin por `--cwd` y por `BACKLOG_CWD`, proyecto roto antes y después de
    cambiar de raíz, y arranque sin proyecto; `init-required` con el nombre en
    corchetes, un solo bloque `## Debug` y una única línea `Resolved
    directory`;
  - esquemas de los cuatro tools dependientes de configuración a lo largo de
    los cambios de raíz y con configuración rota;
  - cancelación no vacua: las tres sondas (`tools/list`,
    `resources/read` y `tools/call document_list`) suprimen la respuesta
    cancelada y responden la siguiente, y su control sin cancelación responde
    ambas;
  - ciclo de vida: cierre de `stdin`, cierre de `stdout` y señales `SIGINT`,
    `SIGTERM`, `SIGHUP` y `SIGPIPE`, todos con código `0`;
  - comandos CLI `instructions` y `agents` comparados contra el oráculo;
  - esquemas de los cuatro tools con proyectos sin normalizar
    (`["Core", "core", " WEB ", "", "  "]` → enum `["Core", "WEB"]`) y con
    proyectos en blanco (campo omitido), más `config get projects`;
  - `agents --update-instructions` en TTY real (pty) y por pipe: selección de
    dos ficheros, refresco de un bloque obsoleto eliminando el bloque MCP
    heredado, sin selección, EOF sin escrituras y fuera de proyecto; cada
    caso compara código de salida, resumen y árbol de ficheros.
  El recibo tiene 158 casos y sale 0 solo si todos son `PASS`.
- `crates/hodei-boards/tests/mcp_stdio.rs` abre sesiones stdio reales contra
  un proyecto temporal (20 tests: protocolo, familias de tools, roots, pin,
  `init-required`, esquemas, cancelación y cierres), y
  `crates/hodei-boards/tests/cli.rs` cubre `--help`, `instructions` y el
  selector de `agents` por pipe (selección, sin selección, EOF y fuera de
  proyecto).
- Recibo: `compat/evidence/hdb-17/receipt.json`.

### Límites honestos (PAR-12)

- Los metadatos de las tools, el texto de las guías de workflow y la plantilla
  de `init-required` se versionan como assets capturados del oráculo fijado
  (`crates/hodei-boards/assets/mcp/`); los cuatro esquemas dependientes de la
  configuración se generan en código y se comparan contra el oráculo en cada
  recibo.
- La paridad de MCP se certifica **solo** por el canal stdio con un cliente de
  protocolo. Los casos de CLI o HTTP de rust-anything se reutilizan únicamente
  para reglas compartidas y no se presentan como certificación MCP.
- Las secuencias del recibo comparan respuesta y efectos de todas las familias
  de tools y de los comandos de instrucciones; las entradas fuera de esas
  secuencias comparten los mismos handlers y renderizadores del núcleo, pero
  no se certifican una a una.
- Los tools `workspace_*` y la interpretación de un manifiesto workspace en
  las raíces declaradas pertenecen a PAR-17 y no se anuncian ni se simulan en
  este corte. Tampoco existe transporte MCP HTTP: la API local de PAR-13 es
  REST.
- `agents --update-instructions` en contexto workspace (manifiesto
  `backlog-workspace.yml`, `.backlog-workspace` y `--workspace-file`) queda
  para PAR-17, dueño del manifiesto: en una carpeta solo-workspace el
  candidato responde el error de «sin proyecto» en lugar del selector.
- El render del selector reproduce el texto, las teclas y los resúmenes del
  oráculo, pero no la secuencia ANSI de redibujo de clack byte a byte; la
  comparación del recibo usa código de salida, líneas de resumen y contenido
  de ficheros. Fuera de proyecto, el oráculo vuelca el stack de su binario
  compilado en `stderr` y el candidato imprime el título y el mensaje; el
  código de salida (`1`) y ambas líneas coinciden.

## PAR-14 / HDB-20: interfaz React heredada y recorridos de navegador

- **Bundle servido.** El candidato embebe el bundle del cliente original
  fijado (`crates/hodei-boards/assets/web/`: `index.html`,
  `chunk-xptqq6s8.js`, `chunk-t03whq8k.css`, `favicon-nj6r3f8v.png`) y lo
  sirve en `GET /` y en las rutas SPA de proyecto (lista, tablero, hitos,
  borradores, documentación, decisiones, estadísticas y ajustes); las
  rutas workspace son PAR-17. CSS y favicon son byte a byte el artefacto
  del oráculo; el JS es desde HDB-58 un rebuild con el arreglo del campo
  de responsable y desde HDB-59 con la operabilidad del cliente (Escape,
  nombres accesibles, `data-testid`, WebMCP defensivo y descarga en el
  navegador en vez del editor del servidor), desde HDB-60 con la papelera
  en la GUI y la confirmación propia al archivar y borrar y desde HDB-61 con
  la coordinación visible en el detalle (claim/renew/release, evidencia por
  criterio y copia de la cápsula de contexto). La procedencia, la MIT de Backlog.md y la OFL de las
  fuentes Geist están en `crates/hodei-boards/assets/web/NOTICE.md`. El
  frontend es heredado y transitorio: no se anuncia 100 % Rust.
- **Rebuild offline.** `bun scripts/build.ts` con
  `BACKLOG_BUILD_OUTDIR` desde el snapshot fijado (Bun 1.3.13, sin red)
  reproduce CSS y favicon byte a byte; el JS difiere solo en la constante
  `process.platform === "win32"` que el build compilado del oráculo pliega
  a `false` y en el hash del nombre de chunk, sin efecto en navegador.
  Hasta HDB-20 se servía el artefacto del oráculo verificado en el recibo;
  desde HDB-58 se sirve el rebuild con los arreglos, y el recibo registra
  la divergencia. La receta y la convención de `data-testid` están en
  `crates/hodei-boards/assets/web/NOTICE.md`.
- **Evidencia de navegador.** `compat/runner/hdb20_browser_journeys.py
  --candidate-bin <bin>` ejecuta 20 recorridos con Chromium headless de
  Playwright contra ambos servidores (mismo fixture con mtimes
  estampados, viewport 1440x1000, locale `en-US`, tema claro fijado):
  lista, búsqueda con `Ctrl+K` y foco, panel y página de tarea con
  deeplinks, edición de criterio AC con guardado, guarda de cambios sin
  guardar (diálogo «Discard unsaved changes and leave this task?»,
  descartar se queda y aceptar sale sin escribir), error de concurrencia
  visible tras escritura externa, cierre con `Escape` y vuelta a la lista,
  aviso de enlace inválido, DnD de tablero lista→En curso verificado por
  API, documentación y decisiones con detalle, hitos, borradores,
  estadísticas, ajustes con toggle de tema, preguntas de tarea y cambio
  externo en vivo por WebSocket, selección múltiple en tablero
  (`Ctrl+clic` en dos tarjetas, barra «2 selected», `Escape` limpia y
  movimiento por lote verificado por API), reordenación intra-columna
  por DnD dentro de «In Progress» verificada por el ordinal persistido
  en ambos servidores, y estado de carga aislado reteniendo las
  respuestas API de datos (`/api/search`, `/api/task/`) en el driver
  (esqueleto `[aria-label="Loading tasks"]` en lista/tablero,
  `aria-busy="true"` sin contenido en el detalle de tarea y
  «Loading statistics…», con liberación y carga posterior). Salida:
  `compat/evidence/hdb-20/journeys.json` y capturas en
  `screenshots/{oracle,candidate,empty-*}/`. Las peticiones del cliente
  no salen del origen local (cero hosts externos; el conteo por
  servidor queda en `journeys.json`); los `501` repetidos son la sonda
  de duplicados de PAR-21, clasificada y sin efecto en los recorridos.
  Las capturas `loading-*` se conservan con su SHA-256 en el paso
  `loading_states_isolated` pero no entran en la comparación de píxeles,
  porque dependen de la fase de la animación `pulse`; ese estado se
  verifica por aserciones DOM en ambos servidores.
- **Comparación visual.** `compat/runner/hdb20_receipt.py --candidate-bin
  <bin>` agrega assets, recorridos y diferencias de píxeles por familia en
  `compat/evidence/hdb-20/receipt.json`, atribuido al HEAD y al SHA-256
  del candidato. Umbral declarado: idéntica si el delta máximo es 0;
  antialiasing-o-tiempo si difiere ≤0,5 % de píxeles; estructural por
  encima. En la ejecución registrada ninguna familia es estructural: la
  región distinta es el pie `v0.1.0`/`v1.57.4` (la versión propia del
  candidato frente a la del oráculo), verificada mirando las capturas.
- **Límites.** La navegación workspace completa es PAR-17 y el
  mantenimiento (diagnóstico de duplicados, reparación y cleanup) es
  PAR-21: este corte no los acredita ni los simula como terminados; las
  familias de mantenimiento quedan pendientes de PAR-21 también en la
  comparación visual. Un único Chromium/viewport/tema; el tema oscuro solo
  se ejercita con el toggle de ajustes. Las capturas REST de HDB-16
  (PAR-13) enlazan estos recorridos pero no sustituyen la evidencia de
  navegador (AC7).

## Evidencia alojada HST-04: federación de fuentes (HDB-32)

El recibo versionado `compat/evidence/hdb-32/receipt.json` se regenera con
`python3 compat/runner/hdb32_receipt.py`. Ejecuta las pruebas puras del
núcleo (`hodei-boards-core federation`), la suite de integración alojada
`federation` sobre el router HTTP real y repositorios Git reales, y las
suites de regresión tocadas (`interfaces` y `registry`), además de
`cargo fmt --all -- --check`. La evidencia atribuye `head` y
`treeDirtyAtGeneration`, y cada AC solo figura como `PASS` si cargo lo
ejecutó en esa corrida.

Alcance verificado: identidades globales distintas para el mismo ID visible
en dos fuentes; edición condicional que solo cambia el fichero y la ref del
propietario; cobertura parcial o desconocida ante fallo, falta de permiso o
límite agotado sin ausencia falsa y con redacción de fuentes denegadas (tanto
de fuentes completas como de elementos concretos dentro de una fuente
legible); invalidación del índice por cambio externo (commit o edición sin
commit) y conflicto recuperable ante ref adelantada o `expectedFileRevision`
obsoleta antes de sobrescribir; borrado y reconstrucción del índice con la
misma vista autorizada sin escribir tareas ni mover refs; navegación que
distingue repositorio de planificación, repositorio de código y vista sin
copias editables; y respuestas con revisiones por fuente distinguiendo SHA
de Git de generaciones de proveedor sin snapshot global atómico. Las rutas
HTTP de federación exigen `ReadProject`, `WriteProject` y
`WriteSource`/`WriteWorkItem` y fallan cerradas (401/403/404), verificado
con pruebas de autorización de ruta.

Límites declarados: federación de solo lectura en un sentido, sin
sincronización bidireccional ni atomicidad entre repositorios; sin servicio
de grafo global ni acceso directo a Dgraph; el índice derivado es en memoria
y reconstruible desde las fuentes canónicas y el registro. No se modifican
denominadores de paridad; el manifiesto y la matriz de HDB-28 solo registran
la política alojada `politica_alojada_hdb32` de esta superficie HST sin
alterar el contrato local compatible.

## Límites honestos

Nada de esto declara paridad completa del port. `NOT_RUN`, `BLOCKED` o
`STALE` no se presentan como `PASS`. Las filas `DISCOVERED` y las familias
parciales/desconocidas de `obligations` siguen abiertas hasta que sus
tareas `PAR-*` las ejecuten contra el oráculo fijado.

## PAR-15: TUI de tareas y tablero (HDB-18)

- **Superficie nueva sobre contratos verificados.** `crates/hodei-boards/src/tui.rs`
  abre la vista unificada (lista ↔ tablero con Tab, detalle y composer) desde
  `board`, `task list` y `task view` solo cuando stdin+stdout son TTY; en pipe
  se conserva la salida previa y `board` imprime el tablero Markdown del
  snapshot. Mutaciones reutilizadas: `create_task`, `archive_task` y
  `move_tasks_to_status` (resultados parciales incluidos). Atajos del inventario
  sin cambiar: `q`/Ctrl-C, Tab, j/k y flechas, `g/G`, PgUp/PgDn, `/`, `f`,
  `s/p/t/u`, `n`, `e`, `m/M` + Shift+flechas en modo mover, `v`, `y` (OSC 52),
  `a`, `?`.
- **Evidencia PTY.** `compat/runner/hdb18_receipt.py` conduce un PTY real con
  tamaño/teclas/señales controlados (nunca pipes para lo interactivo) y guarda
  `compat/evidence/hdb-18/receipt.json` más transcripciones: lista-detalle-
  búsqueda, mover varias al tablero, vertical+resize, handoff de editor
  externo, SIGTERM/Ctrl-C sin procesos vivos, emoji/ancho y el diferencial de
  pipe del export sobre el mismo proyecto. Los tests de lógica pura viven en
  `tui::tests`.
- **Diferencias registradas (sin réplica del snapshot).** Estilos por defecto
  de ratatui frente a los temas de blessed; composer reducido a
  título/estado/prioridad/tipo (resto de campos `NOT_RUN`); mouse limitado a
  clic/rueda (arrastre `NOT_RUN`); `Shift+H` sin persistencia en config;
  `board export --readme/--export-version` ya implementados sobre el
  export compartido (completados en PAR-18/HDB-25). El orden del
  export con marcas iguales es inestable en el propio oráculo (carrera de su
  carga asíncrona); el candidato aplica el comparador declarado en
  `src/board.ts`. Detalle en `compat/evidence/hdb-18/README.md`.
- **Dependencias offline.** ratatui 0.29 + crossterm 0.28 con dos parches
  vendorizados en `vendor/`: `unicode-width` (pin exacto `=0.2.0` de ratatui
  no presente en caché; se publica la 0.2.3 cacheada como 0.2.0) y
  `signal-hook 0.3.18` (ausente de la caché). `cargo build --offline` pasa en
  limpio con el `Cargo.lock` versionado.

## PAR-18: exportaciones reproducibles (HDB-25)

- **Board export completo.** `board export [filename] [--force] [--readme]
  [--export-version <v>]` reproduce el contrato del snapshot
  (`src/cli.ts`, `src/board.ts`, `src/readme.ts`): fichero con prompt de
  sobreescritura (en pipe el prompt solo llega a TTY y el EOF cancela en
  silencio), README con marcadores preservando el texto ajeno (la ruta
  es el directorio de trabajo del proceso, como en el snapshot),
  agrupación de subtareas bajo el padre con el mismo estado, bloqueo por
  duplicados antes de escribir y carga cross-branch con sus líneas de
  progreso cuando `check_active_branches` está activo. Lo ya verificado
  en HDB-18 (export Markdown del pipe y reglas de marcadores) se conserva
  y se completa.
- **Browser export estático.** `browser export <directory>
  [--tasks|--docs|--decisions|--milestones]` escribe el sitio de solo
  lectura del snapshot (`src/server/browser-export.ts`): snapshot JSON
  embebido con el subconjunto de config publicado, shell transformada
  (sin `<base>` ni shell-refresh, rutas relativas, `noindex`), assets
  del bundle byte a byte y adjuntos `assets/` referenciados con
  manifiesto y poda. Escritura deshabilitada como upstream: sin
  controles de escritura ni peticiones API en el cliente.
- **Workspace acotado.** Sin proyecto seleccionado se rechaza en la raíz
  del workspace; con `--workspace-project` todo se resuelve dentro del
  proyecto; `--file` rechaza con el mensaje del snapshot.
- **Evidencia.** `compat/runner/hdb25_receipt.py` genera
  `compat/evidence/hdb-25/receipt.json` (40/40 PASS) sobre
  `compat/fixtures/hdb25-export/`: comparación por bytes del
  fichero/README/shell/assets (salvo timestamp y versión declarados) y
  semántica del snapshot, navegación del sitio en Chromium headless sin
  servidor (0 peticiones externas y 0 `/api/`), prompt por pipe y caso
  PTY del candidato. Detalle y limitaciones en
  `compat/evidence/hdb-25/README.md`.

## AG-02: capsulas de contexto compartidas (HDB-30)

- **Cápsula determinista y versionada.** `hodei-boards-core::context`
  construye `ContextCapsule` (`hodei-boards/context-capsule@1`) con
  autoridad confiable, identidad HRN, manifiesto por fuente, criterios y
  bloqueos decisivos, omisiones declaradas y procedencia SHA-256; el cuerpo
  medido excluye `omissions`, `budget`, `provenance` y `checkpoint`, y el
  bloque obligatorio nunca se trunca (`BUDGET_INSUFFICIENT` con mínimo,
  unidad, contador y referencias autorizadas).
- **Checkpoints y delta.** Un checkpoint de otro tenant, fuente, esquema o
  tarea se rechaza (`CHECKPOINT_REJECTED`); uno demasiado antiguo produce
  `resync` explícito sin delta; uno fresco explica criterios modificados,
  dependencias cambiadas y evidencia retirada sobre dos snapshots exactos.
- **Superficies compartidas.** CLI `context`, MCP local `task_context_capsule`,
  MCP alojado `task_context_capsule`, API `GET|POST /api/tasks/{id}/context`
  y el panel TUI (`c` en el detalle) serializan el mismo DTO y las mismas
  omisiones; el perfil alojado aplica la puerta de visibilidad, cuenta
  bloqueos ocultos sin nombrarlos y reutiliza el confinamiento de evidencia.
- **Evidencia.** `python3 compat/runner/hdb30_receipt.py` ejecuta las suites
  puras (`hodei-boards-core context`), la integración `context_capsule`, el
  test unitario TUI, las regresiones (`api_local`, `cli`,
  `hosted_authorization`, `hosted_isolation`, `semantic_query`, `claims`,
  `evidence`, `evidence_hosted`), `cargo fmt --check` y
  escenarios end-to-end con el binario en un proyecto temporal, y deja el
  recibo en `compat/evidence/hdb-30/receipt.json`.

## AG-04 / HDB-34: propuestas de cambio con conflictos recuperables (2026-12-18)

- **Preview y apply comparten pipeline.** `preview_changes` y
  `apply_change` (en `crates/hodei-boards/src/task_changes.rs`) usan la
  misma validación y el mismo alcance visible que `edit_task`
  (`preview_edit_task_with_visible_ids` no adquiere locks ni escribe;
  `edit_task_with_visible_ids` reejecuta con la revisión esperada y el
  timestamp congelado). El preview solo escribe en el sidecar
  `<backlog>/.proposals/`; no reserva locks ni claims.
- **Token no transferible y revalidado.** `hodei-boards-core::proposal`
  define el binding tenant/actor/scope, el snapshot de claim, la
  huella determinista del token y `reconcile_pending`. El token
  `hdbprev1-<sha256>` falla con `PREVIEW_TOKEN_NOT_TRANSFERABLE` si lo
  presenta otro tenant, actor o scope, y se revalida contra claim
  vigente (`CLAIM_CHANGED`) y revisión esperada antes de cada efecto.
- **Conflictos recuperables.** Si la tarea cambió entre preview y apply,
  el recibo es `rejected/TASK_CHANGED` sin tocar el fichero, se muestra
  `ConflictView` con original, propuesta y vigente, se preserva el
  candidato en `.proposals/drafts` y `redo` reconstruye una propuesta
  nueva contra el estado actual con token nuevo (`replacesToken`).
  También se preserva el candidato en fallos y respuestas perdidas.
- **Recibos por elemento sin transacción distribuida.** `BatchReceipt`
  reporta `confirmed`/`rejected`/`failed`/`indeterminate` por
  elemento; solo `confirmed` lleva `receiptId` (`rcpt-*`) y
  `resultingRevision` (SHA-256 de 64 hex). Reintentar el mismo lote
  reutiliza el confirmado por identidad de operación
  (`item_operation_id`) sin duplicar el efecto; una respuesta perdida se
  reconcilia por identidad y revisión observada antes de repetir. La
  contención de lock se reporta como `failed/LOCKED`, no como
  indeterminada.
- **Superficies y UI.** CLI `task change preview|apply|view|redo|draft`,
  tools MCP `task_change_*`, API local
  `/api/tasks/changes/preview|apply|draft|redo` y
  `GET /api/tasks/changes/{token}`; UI Hodei en
  `/hodei/changes/{token}` + `/hodei/changes.js` (script externo
  self-hosted, sin `innerHTML`, confirmación solo con `state ===
  'confirmed'` + `receiptId` + `resultingRevision`). El bundle React
  upstream no se toca.
- **Perfil alojado.** El binding usa cuenta, sujeto verificado y HRN de
  la fuente; los claims se precargan del `HostedClaimService`; sin
  servicio compuesto las rutas responden `503` fail-closed (sin fallback
  a fichero); preview exige autoridad de escritura sobre la tarea (un
  diff no concede permisos); `.proposals` se confina al root canónico y
  un symlink escapado responde 404 uniforme sin escribir fuera.
- **Contrato batch Backlog intacto.** Toda respuesta ampliada declara
  `capability: "hodei-boards/change-proposal@1"` y
  `baselineBatchContract: "backlog.md/batch@baseline"`; `task edit`
  multi-ID y sus lotes con éxito parcial no cambian.
- **Límites.** Sin CRDT ni edición simultánea carácter a carácter; un
  diff no concede permisos; sin rollback global de commits entre repos;
  la reconciliación usa el sidecar local y no sustituye un journal
  externo al proyecto.
- **Evidencia.** `compat/runner/hdb34_receipt.py` ejecuta suites puras,
  locales, alojadas, MCP y regresiones, compila el binario, conduce
  escenarios CLI end-to-end en proyectos temporales bajo `/tmp`, comprueba
  `cargo fmt --all -- --check` y escribe
  `compat/evidence/hdb-34/receipt.json` con veredicto por AC. Ningún caso
  es `PASS` sin haberse ejecutado en el runner.

## UX-02 / HDB-40: planificación por equipos e iteraciones (2026-12-18)

- **Extensión sin segunda entidad.** Equipo, tipo e iteración viven
  solo en `hodei.planning` (EXT-01 v1) de la propia tarea; el baseline
  conserva el bloque desconocido verbatim y el original sigue editando
  la tarea sin pérdida (comprobado con el binario oráculo fijado).
- **Escritura quirúrgica.** `plan assign` y `plan move-iteration`
  editan solo las líneas del sub-bloque, con lock por tarea y escritura
  atómica: ni estado, ni criterios, ni `updated_date`, ni campos
  ajenos cambian; repetir la asignación es byte-estable. Versión no
  interpretada, bloque no parseable, estilo flow y duplicados se
  rechazan sin escribir.
- **Vistas sobre el motor UX-01.** `plan iteration|backlog|hierarchy`
  y `GET /api/work/backlog|iteration|hierarchy/{id}` consumen el mismo
  corpus autorizado y scope que My Work: estados configurados (el
  terminal es el completado), explicación de agrupación, trabajo sin
  asignar siempre visible y separado del no interpretado, y
  `absentData` declarando capacidad/puntos/productividad/velocidad
  nunca estimados. Sin Scrum, sin puntos y sin productividad individual.
- **Jerarquía ≠ dependencia.** Se reutiliza `parent_task_id` nativo
  (sin árbol paralelo de epics) y se muestra aparte de las dependencias
  directas. Ciclos de padre o de dependencia en una vista se rechazan
  con error claro y sin escrituras; en la masiva quedan por tarea.
- **Masiva con preview.** Sin `--apply` no escribe nada y lista por
  tarea `apply|unchanged|conflict` con su motivo; con `--apply` cada
  conflicto (completada, fuera del alcance autorizado con respuesta
  uniforme, extensión no interpretada, ciclo) no bloquea a las demás
  y reintentar es idempotente.
- **Límites.** `planning:` en estilo flow no se edita (se rechaza);
  la reasignación de padre no forma parte de esta tarea; las vistas
  leen el corpus activo; en alojado sin bytes de fichero la
  planificación se declara ausente; sin superficie TUI de planificación.
- **Evidencia.** `compat/runner/hdb40_receipt.py` ejecuta las suites
  nuevas y de regresión (work experience, extensión, planificación
  HDB-11, API local), compila el binario, conduce escenarios CLI/API
  end-to-end e ida/vuelta con el oráculo en proyectos temporales, y
  escribe `compat/evidence/hdb-40/receipt.json` con veredicto por AC.
  Ningún caso es `PASS` sin haberse ejecutado en el runner.

## Backlog.md 2.x y espacio multiproyecto (HDB-376)

- **Contrato y matriz.** `docs/compatibilidad-backlog-md-2x.md` declara el
  contrato; `compat/parity/backlog-md-2x.json` enumera áreas, casos
  ejecutables PASS/FAIL/NOT_RUN y las divergencias DIV-01..DIV-12 frente al
  oráculo fijado 1.57.4. La matriz 1.57.4 `compat/parity/behaviors.json` no se
  modifica.
- **Fixtures y procedencia.** `compat/fixtures/hdb376-backlogmd-2x`
  (workspace 2.0.0 con mounts `./apps/storefront` y `./services/billing`,
  decisión promovida, hitos, etiquetas, `completed/` y bundle `groma/`
  literal del tarball oficial), `hdb376-backlogmd-1x-categories` (pre-imagen
  1.57.4 con `projects` como categorías) y `hdb376-backlogmd-2x-migrated`
  (resultado de ejecutar el binario oficial 2.0.0 sobre la anterior). Cada
  fixture lleva su `.provenance.json` con URLs, SHA-256 y digest de árbol;
  `python3 compat/runner/hdb376_provenance.py --verify` es el comando
  reproducible. Los comandos literales de adquisición (npm/curl, URLs y
  SHA-256) están en `docs/compatibilidad-backlog-md-2x.md`.
- **Recibo.** `python3 compat/runner/hdb376_receipt.py [--candidate-bin <bin>]
  [--oracle-bin <1.57.4>] [--oracle-2x-bin <2.0.0>]` ejecuta suites selectas
  (backlog lib, decisiones, documentos, config, hitos, import preview,
  managed local project, store local project, core registry, mcp_stdio),
  escenarios CLI sobre copias de los fixtures y la validación de
  matriz/documentación; escribe `compat/evidence/hdb-376/receipt.json` con
  veredicto por AC y por DoD. La matriz y el recibo comparten el mismo
  conjunto exacto de casos y recuento, y `notRun` excluye cualquier caso
  ejecutado y aprobado. `--oracle-2x-bin` es opcional: la evidencia anclada
  lo pasa y exige PASS; sin él el diferencial estructural 2.0.0 queda
  `NOT_RUN` y solo entonces entra en `notRun`. La suite
  `managed_local_project` cubre el export Markdown y `hodei-boards-store`
  `local_project` cubre la importación y el round-trip.
- **Contrato Rust.** `hodei_boards_backlog::read_backlogmd_v2_workspace`
  resuelve los mounts de `backlog/config.yml` en solo lectura (no confunde
  categorías 1.57.4 con mounts, no escribe, no crea manifiesto ni locks) y
  `preview_import` inventaría raíz y miembros con origen y prefijo por
  `tree_path`, podando mounts descendientes en el walk de cada miembro para
  no duplicar ficheros anidados; la heurística de mounts exige entrada
  path-like o directorio con configuración Backlog para no confundir
  categorías 1.57.4. Editar decisión o documento con el título sin cambios conserva
  la ruta 2.x existente; las claves desconocidas se preservan como bloques
  crudos.
- **Límites.** Sin vistas/servidor Groma, sin CLI de import/export XDG, sin
  auto-upgrade 1.x→2.x, sin esquema JSON v2, sin reclamar paridad byte a byte
  con el binario 2.0.0; la evidencia y los NOT_RUN están en el recibo.
