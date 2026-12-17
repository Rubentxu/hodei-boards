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
  etiquetas DNS, IPv4/IPv6 y corchetes; listas flow sin cerrar; numéricos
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
- `compat/fixtures/par03-*` y `compat/scenarios/par03-*.json`: casos de
  PAR-03 para creación/edición preservadora (`unknown-metadata`), rechazo de
  anclas/merges YAML (`anchor-merge`), resolución de IDs con prefijo/ceros y
  rutas con puntos (`zero-padded`), ambigüedad fail-closed (`ambiguous`),
  contención de lock por tarea (`held-task-lock`), CRLF y symlink/modo
  (`crlf`), tarea enlazada por symlink con edición y renombrado
  (`symlink-task`), validación de argumentos/estados y observadores de
  integridad.

## Runner local

```bash
python3 compat/runner/run_compat.py oracle-selfcheck
python3 compat/runner/run_compat.py self-test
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

## Evidencia PAR-02 reproducible

El recibo versionado `compat/evidence/par02/receipt.json` se regenera con el
script versionado `compat/runner/par02_receipt.py`, que ejecuta todos los
escenarios `compat/scenarios/par02-*.json` contra el oráculo fijado y el
binario candidato indicado, y agrega resultado, diferencias, canales y
digests de referencia y de fixtures:

```bash
python3 compat/runner/par02_receipt.py --candidate-bin <ruta-al-binario-release>
```

El script no deja evidencia temporal en el repositorio y devuelve exit 0 solo
si todos los escenarios terminan en `PASS`.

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
  visibles en `discovered_pending`.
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
- **Interoperabilidad de locks (AC6).**
  `compat/runner/check_lock_interop.py` ejecuta el test Rust
  `crates/hodei-boards/tests/lock_interop.rs` (activado por variables de
  entorno del laboratorio) contra el ejecutable fijado y el
  `proper-lockfile` del snapshot. El recibo
  `compat/evidence/hdb-5/lock-interop.json` demuestra en ambas direcciones
  que el lock `backlog/.locks/task-<id>` bloquea al otro programa con el
  mensaje de contención del contrato, que al liberar la edición funciona y
  que un lock Rust retenido 11s (más que `stale=10s`) sigue bloqueando al
  oráculo por el heartbeat de mtime. La propiedad del lock se sigue por el
  mtime del directorio (la misma señal que upstream, sin escribir entradas
  dentro para no romper su `rmdir`): el heartbeat verifica que el mtime sigue
  siendo el propio y tiene menos de la mitad del intervalo stale antes de
  refrescar, un guard no borra ni refresca un lock ajeno o vencido y la
  mutación falla cerrada antes de escribir si la propiedad se perdió; antes de
  cada `rename` se re-verifica la propiedad y que los bytes del fichero sigan
  siendo los releídos bajo lock (si no, `TaskChanged`), y un rollback de
  renombrado solo se ejecuta si la propiedad y la identidad del fichero siguen
  siendo las propias y el destino está libre. Los movimientos de ruta usan
  enlace duro atómico sin reemplazo (`hard_link` + retirada del origen) para no
  pisar un destino creado entre la comprobación y el movimiento; si el sistema
  de ficheros no admite enlaces duros, falla cerrado. La ventana residual entre
  comprobar y liberar/escribir es inherente al protocolo de directorios: sin un
  protocolo cooperativo con fencing entre ambos escritores, un proceso
  suspendido tras comprobar puede ser superado por la recuperación stale del
  oráculo; el margen de frescura acota la ventana y el candidato falla cerrado
  al detectar la pérdida. Limitaciones explícitas registradas en el recibo: no se declara
  coexistencia simultánea de dos escritores; Rust no reclama locks obsoletos
  de un proceso caído (el oráculo sí aplica recuperación stale sobre el
  directorio vacío); la contención cruzada del lock de creación (timeout de
  30s) no se ejecuta por coste.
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
- **Límites declarados.** `doc search` pertenece a PAR-09/HDB-15; los textos
  de `--help` mantienen el estilo conciso del producto y no replican la ayuda
  de commander del oráculo; el parser YAML propio cubre los casos observados
  y las construcciones exóticas no ejercitadas pueden divergir; Rust no
  reclama locks obsoletos (fail-closed) mientras el oráculo reclaima
  directorios con más de 10s; no se declara coexistencia simultánea de dos
  escritores y el lock de creación (timeout de 30s) no se cruza entre
  implementaciones por coste.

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

## Límites honestos

Nada de esto declara paridad completa del port. `NOT_RUN`, `BLOCKED` o
`STALE` no se presentan como `PASS`. Las filas `DISCOVERED` y las familias
parciales/desconocidas de `obligations` siguen abiertas hasta que sus
tareas `PAR-*` las ejecuten contra el oráculo fijado.
