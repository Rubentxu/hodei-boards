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
(tag `v2.0.0`, commit `f205765ae432c179cf21d5c634beb1c513032941`; SHA-256 de
tarballs y binario en cada `.provenance.json`). El bundle `groma/` del fixture
multiproyecto se copió literal del tarball oficial de fuentes `v2.0.0`.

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

`--oracle-2x-bin` es opcional: sin él el caso de diferencial estructural
contra 2.0.0 queda `NOT_RUN` y no cuenta como `PASS`. El recibo solo marca
`PASS` lo que ejecuta de verdad.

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
  o leer un workspace 2.x.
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
- Diferencial estructural contra el binario oficial 2.0.0 sin
  `--oracle-2x-bin`: queda `NOT_RUN`.
- CLI de import/export XDG (`cli_xdg_export_import`): no existe; solo API.
- Esquema JSON v2 y auto-upgrade 1.x→2.x: no reclamados.
- PipelineK completo y `cargo clippy` del workspace: fuera del presupuesto de
  esta tarea; la puerta de formato ejecutada es
  `rustfmt --check --edition 2021 --config skip_children=true` sobre los ficheros
  Rust tocados (la base tiene diffs previos de rustfmt ajenos) y las suites
  selectas del recibo.
