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
  `config set defaultPort`) y tareas Markdown malformadas (sin frontmatter,
  frontmatter sin cierre, apertura no YAML y `dependencies` con mapeos o
  listas anidadas).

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
`{WORKDIR}` y `channels` propios. Se niega a evaluar si el escenario, el
fixture o el ejecutable no coinciden con `compat/oracle.lock` (`STALE`) y
marca `BLOCKED` si falta el ejecutable o el fixture. Los escenarios
`par02-*` declaran `fixture_config_sha256` cuando el fixture tiene
`backlog/config.yml` y `fixture_tree_sha256` sobre todo el árbol del
fixture; alterar cualquier fichero de esos fixtures produce `STALE`. La
evidencia de la última ejecución queda en `compat/evidence/latest/` con
`receipt.json`, `comparison.json` y las capturas por paso.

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

## Piloto rust-anything

`compat/pilot/` conserva el piloto de `RA2-01` a `RA2-03`: entradas del
recorder, recibo con procesos y digests, casos de entrada registrados y los
replays. `app record` ejecutó `bun src/cli.ts` con el runtime Bun real del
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
