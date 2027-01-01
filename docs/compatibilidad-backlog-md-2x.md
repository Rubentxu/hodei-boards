# Compatibilidad con Backlog.md 2.x y espacio multiproyecto (HDB-376)

Esta página declara el contrato de compatibilidad de Hodei Boards con
Backlog.md 2.x, sus límites explícitos y las divergencias frente al oráculo
fijado 1.57.4 (`compat/oracle.lock`, commit `236629be`). No es una promesa
de port completo de la superficie 2.x: es la matriz verificable de lo que se
lee, edita y reescribe sin corromper.

## Referencias versionadas

| Pieza | Ruta |
| --- | --- |
| Matriz de compatibilidad | `compat/parity/backlog-md-2x.json` |
| Fixture workspace 2.x (multiproyecto, Groma, decision promovida) | `compat/fixtures/hdb376-backlogmd-2x/` + `.provenance.json` |
| Fixture 1.57.4 con categorías (pre-migración) | `compat/fixtures/hdb376-backlogmd-1x-categories/` + `.provenance.json` |
| Fixture migrado por el binario oficial 2.0.0 | `compat/fixtures/hdb376-backlogmd-2x-migrated/` + `.provenance.json` |
| Script de procedencia | `compat/runner/hdb376_provenance.py` |
| Recibo ejecutable | `compat/runner/hdb376_receipt.py` |
| Evidencia | `compat/evidence/hdb-376/receipt.json` |

Los fixtures se generaron con el binario oficial npm de Backlog.md 2.0.0
(tag `v2.0.0`, commit `f205765ae432c179cf21d5c634beb1c513032941`). El bundle
`groma/` del fixture multiproyecto se copió literal del tarball oficial de
fuentes `v2.0.0`. Los fixtures están versionados y el runner nunca descarga
nada: la adquisición se documenta para reproducir su procedencia.

### Adquisición literal de los artefactos oficiales

```bash
# 1. Launcher y binario linux-x64 de Backlog.md 2.0.0 desde npm
npm install --prefix /tmp/hdb376-npm backlog.md@2.0.0

# Equivalentes curl exactos a los tarballs del registro npm
curl -fsSL -o /tmp/hdb376-npm/backlog.md-2.0.0.tgz \
  https://registry.npmjs.org/backlog.md/-/backlog.md-2.0.0.tgz
curl -fsSL -o /tmp/hdb376-npm/backlog.md-linux-x64-2.0.0.tgz \
  https://registry.npmjs.org/backlog.md-linux-x64/-/backlog.md-linux-x64-2.0.0.tgz

# 2. Fuentes v2.0.0 para copiar groma/ literal
mkdir -p /tmp/hdb376-upstream
curl -fsSL -o /tmp/hdb376-upstream/Backlog.md-2.0.0.tar.gz \
  https://codeload.github.com/MrLesk/Backlog.md/tar.gz/refs/tags/v2.0.0
tar -xzf /tmp/hdb376-upstream/Backlog.md-2.0.0.tar.gz -C /tmp/hdb376-upstream

# 3. Verificación de SHA-256 registrados
printf '%s  %s\n' ff33b445b93416549dd0ce4603dfd62852e3a8c1184b5b51ab594f660f2876ef /tmp/hdb376-npm/backlog.md-2.0.0.tgz | sha256sum -c -
printf '%s  %s\n' dae59d737003dd4351fb6fd912c301cc46966cf7d0471e64db1481ad81565073 /tmp/hdb376-npm/backlog.md-linux-x64-2.0.0.tgz | sha256sum -c -
printf '%s  %s\n' ee983350e30ddd1c15505943e25787f425ffd8976b57df3285f6d2242846883c /tmp/hdb376-upstream/Backlog.md-2.0.0.tar.gz | sha256sum -c -
# Binario ejecutado: /tmp/hdb376-npm/node_modules/backlog.md-linux-x64/backlog
printf '%s  %s\n' bbfb0070e9b4ca32a8d041b776c8b2d5ac713d2155b451cb6a6994508dd8a674 /tmp/hdb376-npm/node_modules/backlog.md-linux-x64/backlog | sha256sum -c -
```

| Artefacto | URL | SHA-256 |
| --- | --- | --- |
| Launcher npm `backlog.md@2.0.0` | `https://registry.npmjs.org/backlog.md/-/backlog.md-2.0.0.tgz` | `ff33b445b93416549dd0ce4603dfd62852e3a8c1184b5b51ab594f660f2876ef` |
| Binario `backlog.md-linux-x64@2.0.0` | `https://registry.npmjs.org/backlog.md-linux-x64/-/backlog.md-linux-x64-2.0.0.tgz` | `dae59d737003dd4351fb6fd912c301cc46966cf7d0471e64db1481ad81565073` |
| Fuentes `v2.0.0` (`groma/`) | `https://codeload.github.com/MrLesk/Backlog.md/tar.gz/refs/tags/v2.0.0` | `ee983350e30ddd1c15505943e25787f425ffd8976b57df3285f6d2242846883c` |
| Binario ejecutado `backlog.md-linux-x64/backlog` | extraído del tarball anterior | `bbfb0070e9b4ca32a8d041b776c8b2d5ac713d2155b451cb6a6994508dd8a674` |

Digests de árbol versionados: fixture 2.x `da0405e999e35618b654fdac8963017fed4de5ba5369e369a8bfa8533cc90ec5`
(68 ficheros), migrado `c3be93bcf28fde340e5343da1c0000b62a7b3386ebdafccb502dbee02ae6bbdc`
(6 ficheros) y 1.57.4 con categorías
`62dcc741ca77fd9f01380ca87f1d1a3c039b0179107ebbebd8972f376cdf3cee` (6 ficheros); se verifican con
`python3 compat/runner/hdb376_provenance.py --verify`.

## Comandos reproducibles

```bash
python3 compat/runner/hdb376_provenance.py --verify
python3 compat/runner/hdb376_receipt.py \
  --candidate-bin target/debug/hodei-boards \
  --oracle-bin /ruta/al/backlog-oracle-236629be \
  --oracle-2x-bin /ruta/al/backlog-2.0.0
python3 compat/runner/run_compat.py oracle-selfcheck \
  --candidate-bin target/debug/hodei-boards \
  --oracle-bin /ruta/al/backlog-oracle-236629be
```

`--oracle-2x-bin` es opcional: la evidencia anclada lo pasa y el caso de
diferencial estructural contra 2.0.0 exige `PASS`; sin él el script lo
registra `NOT_RUN` y solo entonces lo añade a `notRun`. El recibo solo marca
`PASS` lo que ejecuta de verdad, `notRun` nunca contiene un caso ejecutado y
aprobado, y la matriz y el recibo comparten el mismo conjunto exacto de casos
(33 en la corrida anclada).

## Contrato por área

- **Tareas, etiquetas, hitos y documentos.** Se leen del workspace,
  raíz y miembros, con `labels`, `milestone`, `references`,
  `modified_files`, ACs y preguntas. Las ediciones conservan los bytes de la
  tarea objetivo que no se tocan (cuerpo, secciones y claves desconocidas) y
  el resto de ficheros del workspace.
- **Decisiones promovidas desde preguntas.** `decision view` expone
  `sourceQuestion` y la pregunta de la tarea conserva `decisionId`; editar la
  decisión conserva `source_question`, `answer_promotion`, el nombre de
  fichero 2.x sin prefijo de ID y los enlaces.
- **Migración de categorías a etiquetas.** El fixture migrado conserva
  `labels` en config, tareas y documentos; editar la configuración cambia
  solo la línea pedida y preserva comentarios, `custom_key`, `labels` y la
  ausencia de `projects`. Un `projects` con categorías 1.57.4 nunca se
  reinterpreta como mounts.
- **Configuración e hitos.** `config set` y `milestone rename` tocan solo su
  objetivo; los mounts `projects: ["./apps/storefront", "./services/billing"]`
  y las referencias `milestone: m-0` permanecen.
- **Disposición multiproyecto.** `read_backlogmd_v2_workspace` resuelve los
  mounts de `backlog/config.yml` en solo lectura (ids slug, profundidad 16,
  ciclos, directorios de datos duplicados y errores por entrada) y
  `preview_import` inventaría raíz y miembros con su origen y `tree_path`
  (`apps` y su hijo `apps/web`) podando los mounts descendientes en el walk
  de cada miembro para no inventariar dos veces ningún fichero, sin escribir
  ni crear `backlog-workspace.yml` ni locks. Pruebas unitarias:
  `nested_mounts_inventory_once_with_their_own_tree_paths`,
  `categories_with_plain_directories_are_not_mounts` y
  `bare_directory_mount_requires_a_backlog_configuration`.
- **Groma.** Los bytes de `groma/` se preservan; su presencia se detecta en
  mounts pero nunca se interpreta como autoridad ni cambia la identidad de
  tareas.
- **MCP propio.** Backlog.md 2.0 retira su MCP; Hodei conserva su servidor
  MCP stdio y `mcp config` como extensión documentada.
- **XDG y checkout.** Ninguna lectura ni edición escribe en XDG; exportar o
  importar Markdown desde XDG es solo la API explícita
  `LocalProject::export_markdown`/`import_markdown`, nunca un efecto de abrir
  o leer un workspace 2.x. La exportación la ejercita
  `managed_local_project` (`cargo test -p hodei-boards --test
  managed_local_project`); la importación y el round-trip los cubre la suite
  `hodei-boards-store` `local_project` (`cargo test -p hodei-boards-store
  --test local_project`).
- **Workspace lógico.** Los mounts 2.x y el manifiesto 1.57.4 son catálogos
  físicos; el Workspace/`ProjectGroup` lógico (HDB-381) sigue separado en
  `hodei-boards-core`.

## Divergencias explícitas frente al oráculo 1.57.4 y frente a 2.x

Cada identificador lo verifica el recibo contra esta página.

- **DIV-01 — `projects`: mounts 2.x frente a categorías 1.57.4.** En 1.57.4
  `projects` lista categorías de tareas; en 2.x lista rutas montadas. Una
  entrada es path-like si empieza por `./` o `../`, contiene un separador o
  es absoluta; una entrada sin separadores solo cuenta como mount si nombra
  un directorio existente que contiene una configuración Backlog legible. Si
  alguna entrada es path-like, todas se resuelven como mounts y las entradas
  sueltas que no sean proyecto quedan como error por entrada. Una lista de
  categorías 1.57.4 (aunque existan directorios con esos nombres sin
  configuración Backlog) se conserva como categorías.
- **DIV-02 — Nombre de fichero de decisiones y documentos.** 2.x usa el slug
  del título sin prefijo de ID. Hodei conserva la ruta existente cuando el
  título no cambia; si cambia el título escribe `{id} - {titulo}.md`
  (convención 1.57.4), no el slug desnudo de 2.x.
- **DIV-03 — `completed/` de 2.x.** Las tareas Done movidas por `cleanup` a
  `backlog/completed/` se leen como `Done` archivadas (`archived: true`); no
  se reclasifican como activas ni se reescriben.
- **DIV-04 — Documentos 2.x con `labels`.** Hodei 1.57.4 posee `tags`; el
  `labels` de documentos 2.x se preserva como frontmatter desconocido crudo
  (bytes conservados, reubicado tras las claves gestionadas al editar) y no se
  expone como tags en las vistas.
- **DIV-05 — Orden de claves desconocidas.** `field_updated_at` y
  `workflow_history` se conservan como bloques crudos byte a byte, pero al
  reserializar pueden quedar tras las claves gestionadas; contenido y enlaces
  no cambian.
- **DIV-06 — `updated_date` y metadatos 2.x.** Al editar, Hodei sella
  `updated_date` con el instante actual como hace 1.57.4, aunque el fichero
  2.x no lo tuviera. Los campos 2.x `field_updated_at` y `workflow_history`
  no se recalculan ni se amplían: se conservan tal cual como bloques
  desconocidos (ver DIV-05), así que `field_updated_at` puede quedar
  desfasado respecto a `updated_date`.
- **DIV-07 — Sin auto-upgrade 1.x a 2.x.** Hodei no ejecuta la migración
  automática de 2.x (`projects` a `labels`, `tags` a `labels`, `AGENTS.md`
  2.0); lee fixtures ya migrados, preserva claves ajenas y nunca reintroduce
  `projects`.
- **DIV-08 — MCP retirado en 2.x.** Hodei mantiene su servidor MCP stdio y
  `mcp config` como extensión propia sin cambiar el contrato MCP 1.57.4.
- **DIV-09 — Groma preservado, nunca autoridad.** El bundle `groma/` se
  conserva byte a byte y no se sirven vistas de arquitectura Groma.
- **DIV-10 — Esquema JSON v2 no reclamado.** Las salidas JSON mantienen
  `schemaVersion` 1; el esquema v2 y la nueva superficie CLI/JSON de 2.x no se
  reclaman.
- **DIV-11 — Workspace físico no redefine el lógico.** Los mounts de
  `backlog/config.yml` y el manifiesto `backlog-workspace.yml` 1.57.4 son
  catálogos físicos; el registro lógico HDB-381 sigue siendo la autoridad.
- **DIV-12 — Export/import XDG solo explícito.** No hay import/export
  implícito al leer o abrir un workspace 2.x; solo la API explícita de
  `LocalProject`.

## Qué no cubre Backlog.md 2.x igual que Hodei

Declarado `NOT_RUN` o fuera de contrato en la matriz:

- Vistas de arquitectura Groma, su servidor y su visor (`groma_architecture_view`,
  `groma_server_or_browser_bundle`): no implementadas; Groma nunca es autoridad.
- Diferencial estructural contra el binario oficial 2.0.0: la evidencia
  anclada lo ejecuta con `--oracle-2x-bin` y exige `PASS`; si se invoca el
  recibo sin ese binario queda `NOT_RUN` y el script lo añade dinámicamente a
  `notRun`.
- CLI de import/export XDG (`cli_xdg_export_import`): no existe; solo API.
- Esquema JSON v2 y auto-upgrade 1.x→2.x: no reclamados.
- PipelineK completo y `cargo clippy` del workspace: fuera del presupuesto de
  esta tarea; la puerta de formato ejecutada es
  `rustfmt --check --edition 2021 --config skip_children=true` sobre los ficheros
  Rust tocados (la base tiene diffs previos de rustfmt ajenos) y las suites
  selectas del recibo.
