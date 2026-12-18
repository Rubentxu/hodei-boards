# HDB-33 (HST-05) — Aislamiento alojado de contenido hostil

Evidencia: `receipt.json` (generado por `compat/runner/hdb33_receipt.py`).
La diferencia de callbacks entre perfil local compatible y alojado
también está declarada en `compat/evidence/hdb-28/manifest.json` y
`matrix.json` (`politica_alojada_hdb33`), sin tocar denominadores
de paridad.

## Diseño (fail-closed, solo perfil alojado)

- **Callbacks**: el local conserva `onStatusChange` (`sh -c`), hooks
  Git, editor configurado y evidence `--run` (paridad PAR-07). El
  alojado los niega en cada ruta: `CallbackProfile::Hosted` no
  spawnea, `execute_command_with_profile(Hosted)` devuelve
  `Blocked`, `commit_files_hosted` no corre ningún hook,
  `open-in-editor` alojado responde 403 antes de resolver el editor
  y la escritura de evidence alojada sigue 503.
- **Rutas**: lecturas alojadas ya canonicalizaban (HDB-27). Ahora
  también las escrituras: `confine_write`/`dir_within_root` en
  documentos alojados y confinamiento del almacén `.evidence`
  (directorio, fichero y lock nunca siguen symlinks plantados).
- **Cuotas** (`HostedLimits`/`TenantQuota`, por cuenta verificada):
  peticiones/ventana, concurrencia (permit RAII: cancelar libera),
  payload e indexación por operación y acumulada. Rechazos limpios
  (413/429) sin efecto parcial; el local no las impone.
- **Render**: CSP estricta solo en alojado, escape de `</script`
  en la exportación y renderer Markdown seguro (sin
  scripts/handlers/`javascript:`/`data:`). El texto de tarea es
  dato: no concede permisos ni ejecuta nada.
- **Auditoría**: actor verificado o `unauthenticated`, operación,
  fuente, revisión de política y resultado en denegaciones de
  cuota/traversal/callback y cancelaciones, sin credenciales ni
  payloads. El outbox pendiente no es entregado hasta el drain.

## Corrección de la verificación adversarial (P1/P2/P3)

La verificación adversarial sobre `e20cf2c` reprodujo dos escapes
que el recibo 29/29 no cubría y una observación menor:

- **P1 — Escape por el directorio del store de tareas.** Con
  `backlog/tasks` sustituido por un symlink a un directorio
  exterior, GET devolvía el marcador exterior (200), PUT
  reescribía el fichero exterior y POST creaba fuera (201): la
  carga y la mutación seguían `file_path` sin confinamiento.
  Corrección en tres capas, solo con puerta alojada:
  1. El guard alojado canonicaliza la **familia completa del
     store** (`tasks`, `archive/tasks`, `drafts`,
     `archive/drafts`, `milestones`, `archive/milestones`,
     `.locks` y `.locks/create`) contra la raíz canónica del
     proyecto (`dir_confined_or_creatable`): un directorio
     existente debe canonicalizar dentro; uno ausente solo pasa
     si puede crearse dentro. Si alguno escapa, toda ruta
     `/api/` alojada de esa fuente responde el **404 uniforme**
     `Not Found` (con auditoría `traversal_denied`) antes de que
     ningún handler cargue, escriba o adquiera locks a través
     del symlink — sin marcador en ninguna respuesta, ni
     parcial, y sin crear nada fuera.
  2. **Fichero individual**: una tarea (o draft, o milestone)
     cuyo propio fichero es un symlink nunca supera el filtro
     de visibles alojado, y toda escritura de tarea/milestone
     pasa antes por `confine_write` sobre el destino (mismo
     seam que documentos): el enlace plantado y su objetivo
     exterior quedan intactos byte a byte. `POST /api/tasks` y
     `POST /api/milestones` además rechazan cuando el directorio
     contiene algún fichero symlink plantado.
  3. El loader de corpus alojado (`FilesystemCorpusLoader`)
     aplica el mismo confinamiento a sus directorios y descarta
     tareas con fichero symlink antes de construir el corpus.
  Las rutas de claims/evidencia comparten el seam:
  `claim_route_load` niega con 404 de tarea ausente cuando el
  store o los locks escapan, y la lectura de evidencia exige
  `.evidence` confinado. Los subdirectorios de lock por tarea o
  registro viven bajo `.locks` confinado; un symlink plantado a
  ese nivel más profundo lo rechaza la propia adquisición del
  lock por contención, nunca lo sigue.
  En el perfil local sin puerta no cambia nada: el mismo
  checkout con symlinks legítimos sigue leyendo, editando y
  creando a través del enlace como antes (caso centinela
  `ac2_local_task_store_symlink_still_works`).
- **P2 — Cuota de payload solo por cabecera.** El payload de
  512 B con límite 64 enviado chunked (sin `Content-Length`)
  devolvía 201 y escribía. Corrección: en ambos guards alojados
  la cuota se cobra sobre los **bytes reales del cuerpo** —
  si la cabecera declara un exceso se rechaza sin leer; en
  cualquier otro caso el cuerpo se lee con tope
  (`read_bounded_body`, memoria acotada al límite más un frame)
  y se cobra el tamaño leído antes de ejecutar el handler. Al
  exceder: 413 `payload_too_large`, cero escritura. Auditoría
  de cabeceras en el resto del servidor: los dos únicos sitios
  que miraban `Content-Length` eran estos guards; no queda
  ningún otro chequeo basado solo en cabeceras.
- **P3 — Rechazos del guard sin CSP.** `hosted_rejection`
  añade ahora las cabeceras de seguridad alojadas (CSP,
  `nosniff`, `referrer-policy`) y todos los rechazos alojados
  de ambos guards pasan por ella. El cargo de indexación
  post-carga/solo-visible queda como observación declarada
  (sin tocar en esta ola): la cuota de indexación se cobra
  tras la carga del corpus visible y no se persigue aquí.

## Segunda corrección adversarial (primos no cubiertos)

La reverificación focal sobre `94e9ed8` cerró la familia de
tareas y el chunked, pero reprodujo cuatro escapes y una
observación menor en primos no cubiertos:

- **P1-1 — Lectura con `docs/`/`decisions/` enlazados.** Con
  `backlog/docs` o `backlog/decisions` sustituidos por un
  symlink a un directorio exterior, `GET /api/docs/doc-1` y
  `GET /api/decisions/decision-1` devolvían 200 con el marcador
  exterior: `hosted_canonical_document_allows` contrastaba el
  fichero canónico contra el directorio del store canonicalizado
  a través del propio symlink. Corrección en dos capas: (1) el
  guard alojado contrasta también `docs`, `archive/docs`,
  `decisions` y `archive/decisions` contra la **raíz canónica
  del proyecto** — si alguno escapa, toda ruta `/api/` alojada
  de esa fuente responde el 404 uniforme `traversal_denied`
  antes de handlers, incluidas las rutas de records del
  workspace que comparten handlers (el guard del workspace
  aplica el mismo contraste a su records store); (2)
  `hosted_canonical_document_allows`,
  `hosted_canonical_decision_allows` y el lector de assets
  exigen además que el directorio contenedor canónico esté
  dentro de la raíz. Un documento/decisión cuyo propio fichero
  es symlink tampoco entra en listados alojados ni en el corpus
  del loader alojado. Control positivo: docs/decisions dentro
  del proyecto siguen 200.
- **P1-2 — Escritura exterior por lotes con fichero enlazado.**
  Con `task-1 - Alpha.md` como symlink a un fichero exterior y
  permiso de escritura sobre TASK-1, `POST /api/tasks/move` y
  `POST /api/tasks/reorder` reescribían el exterior (200):
  particionaban por autorización sin confinamiento por fichero.
  Corrección: la partición de lotes (`hosted_partition_write`)
  trata todo id cuyo fichero no supera `hosted_write_confined`
  como **no escribible** — no se muta, no se nombra en la
  respuesta, cobertura anónima como en HDB-27 — en move,
  reorder y cleanup/execute; la reparación de duplicados aplica
  la misma regla a origen y destino de cada cambio/movimiento,
  y el rebalanceo de move/reorder revierte desde snapshot
  cualquier vecino reescrito sin autorización o sin
  confinamiento. Superficies auditadas con prueba conductual y
  centinela exterior: cleanup/execute y duplicados (antes no
  sondados).
- **P1-3 — `put_config` con `config.yml` enlazado.** Con
  `backlog/config.yml` como symlink a un fichero exterior,
  `PUT /api/config` devolvía 200 y el exterior contenía el
  valor. Corrección: antes de aplicar y guardar, el handler
  confina el destino con `confine_write` (canónico del fichero
  y de su directorio dentro de la raíz; symlink final o
  directorio enlazado fuera, denegado uniforme sin escribir).
  `init_project` sí es una ruta alojada servida
  (`POST /api/init`, WriteSource): su destino (directorio
  backlog normalizado y fichero de config) se confina igual
  antes de crear nada. El resto de llamantes de `save_config`
  (CLI local, MCP stdio, TUI) no son rutas alojadas: corren en
  el perfil local sin puerta y conservan el comportamiento
  observado.
- **Superficies auditadas de la misma familia.** `promote-answer`
  confina en alojado el fichero de la tarea origen y el
  directorio de decisiones antes de promover (un origen
  enlazado no reescribe el exterior ni crea la decisión).
  `move_decision_to_workspace` (escritura entre proyectos)
  confina ambos extremos: el fichero origen en la raíz del
  proyecto y el directorio destino `decisions/` en la raíz del
  workspace; un destino escapado deniega sin publicar nada
  fuera y conserva la copia origen. Ambas con control positivo
  interior.
- **P3 — 404 del guard sin CSP.** El `traversal_denied` del
  guard de proyecto salía por `error_response` (JSON sin
  cabeceras) contra lo declarado. Ahora sale por
  `hosted_rejection` con CSP, `nosniff` y `referrer-policy`,
  igual que el resto de rechazos alojados; el rechazo por
  host/origen alojado y el HEAD del guard también llevan las
  cabeceras cuando hay puerta.
- **Local intacto:** el mismo enlazado lee/escribe/crea en el
  perfil local sin puerta como hoy (casos centinela de tasks,
  docs y config).

## Tercera corrección adversarial (primos de segundo orden)

La reverificación focal sobre `8cffedf` cerró los handlers de la
segunda oleada pero reprodujo primos que compartían loader o
quedaban fuera del destino confinado. Esta vez el arreglo vive
en los seams compartidos, no por handler:

- **P1-A — Lectura fuera por search, subdirectorios y el
  record-index.** `GET /api/search?type=document|decision`
  devolvía `rawContent` de ficheros enlazados fuera (la lista
  ya los filtraba), `docs/link` (subdirectorio de `docs/`
  enlazado fuera) aparecía en lista y search, y
  `GET /workspace/api/record-index` devolvía el contenido
  enlazado. Corrección: un único criterio canónico en los
  loaders visibles compartidos
  (`hosted_visible_documents`/`hosted_visible_decisions` más
  `document_file_confined_to_root`/
  `decision_file_confined_to_root`): en alojado, solo salen
  registros cuyo fichero no es symlink final y cuyo fichero y
  directorio contenedor canónicos quedan dentro de la raíz
  canónica del proyecto y de `docs/`/`archive/docs/` (o
  `decisions/`/`archive/decisions/`). Ese filtro alimenta a
  la vez listas, search, los conjuntos de scrub del overview
  y —con el mismo helper— el record-index del workspace:
  un fichero enlazado fuera ni aparece ni se nombra, y los
  registros bajo un subdirectorio enlazado fuera no aparecen
  en ninguna superficie. Local sin puerta intacto.
- **P1-B — Destino final de documentos sin confinar.**
  `POST /api/docs {path:"link"}` creaba fuera (201), `PUT`
  con `{path:"link"}` movía fuera (200) y archivar con
  `archive/docs/<sub>` enlazado fuera archivaba fuera (200):
  solo se confinaba `docs/`. Corrección en el destino
  final: create y update confinan el directorio destino
  (`docs/` más la subruta ya normalizada) con
  `dir_confined_or_creatable` contra la raíz canónica —
  resolviendo subdirectorios enlazados— antes de escribir
  o mover; el archivo confina la ruta archivada exacta con
  `confine_write` (origen canónico ya exigido). El alias de
  `PUT /api/document-files` hacia un documento gestionado
  comparte el mismo confinamiento de destino, y el archivo
  de decisiones lo espeja. El fichero final lo crea el store
  en exclusiva o lo rechaza si ya existe como enlace, así
  que confinar el directorio destino confina la escritura.
  Control positivo: subdirectorio real nuevo dentro sigue
  201/200.
- **P1-C — Lock de creación en modo git fuera del alcance.**
  Con `filesystem_only: false` y `.git/backlog.md` enlazado
  fuera, `POST /api/tasks` creaba `locks/` fuera (201): el
  lock vive en `<git-common-dir>/backlog.md/locks/create`,
  fuera de la familia `.locks` del guard. Corrección: el
  directorio derivado de git (`create_lock_path`) se suma a
  `store_dirs_confined`, contrastado contra la raíz
  canónica en el guard antes de cualquier handler; escapado,
  toda ruta alojada responde el 404 uniforme sin crear nada
  fuera. En modo filesystem-only es la misma ruta
  `.locks/create` ya cubierta. Otros paths derivados de
  git auditados: los commits (`commit_files`) solo corren
  desde la CLI local —ningún handler alojado commitea— y el
  barrido de worktrees hermanos para reservar IDs es de
  solo lectura, sin escritura alojada.

### Inventario de seams de escritura alojados

| Destino | Estado alojado |
| --- | --- |
| Tareas (alta, edición, move/reorder, cleanup, duplicados, archivo, demote/promote) | Confinado: familia del guard + `confine_write` por fichero + partición/snapshot de lotes |
| Drafts (alta, edición, promote) | Confinado: familia del guard + `confine_write` |
| Milestones (alta, rename, archivo, borrado) | Confinado: familia del guard + `confine_write` origen/destino |
| Documentos (create, put, document-files, archive) | Confinado: origen canónico + destino final (directorio de destino / ruta archivada) |
| Decisiones (create, put, archive) | Confinado: dir del guard + origen canónico; archivo con `confine_write` destino |
| Config (`PUT /api/config`, `POST /api/init`) | Confinado: `confine_write` / directorio backlog + fichero |
| promote-answer, move-to-workspace | Confinado: origen + directorio destino entre proyectos |
| Evidence (lectura/escritura) | Lectura confinada (`.evidence` + store rechaza symlinks); escritura alojada 503 sin escribir |
| Claims y locks por registro/tarea | Confinados: viven bajo `.locks` de la familia del guard |
| Lock de creación (incl. modo git) | Confinado: `.locks/create` y ruta derivada de git en el guard |
| Editor, callbacks, hooks Git, `--run` | Denegados alojado sin spawnear (403/503/Bloqueado) |
| Commits Git, restore/delete de docs/decisiones, TUI/MCP stdio | No aplica alojado: sin ruta HTTP alojada (CLI local) |

## Cuarta corrección adversarial (tercer orden: seam de corpus/export)

La reverificación sobre `a51d009` reprodujo dos escapes P1 en
el seam de `HostedQueryService` —ajeno al criterio de
`local_api`— y una fuga P3. El arreglo vive en el seam
compartido, no por superficie, y converge ambos loaders en
**una** función: `hosted_isolation::file_confined_to_root`
(componente final no symlink; fichero y contenedor canónicos
dentro de la raíz canónica del proyecto; fichero canónico
dentro del directorio canónico del store). Los loaders
visibles de documentos/decisiones de `local_api` delegan en
ella, y la lista alojada de milestones también.

- **P1-1 — Corpus alojado por subdirectorio enlazado.**
  `FilesystemCorpusLoader::load_corpus` solo retenía por
  componente final, pero el walker de documentos sigue
  `docs/link`: un `doc-1` exterior con id permitido entraba
  al corpus y salía por 7 superficies (carga de corpus,
  list/search/export del servicio, export/search HTTP
  alojados y `document_search` MCP alojado). Ahora el retain
  del loader aplica el criterio canónico compartido a
  **tareas, documentos y decisiones** (directorios de tarea:
  activas, archivadas, `completed` heredado y drafts; docs:
  `docs/`/`archive/docs/`; decisiones:
  `decisions/`/`archive/decisions/`), así que el registro
  exterior ni entra al corpus. Inventario auditado del
  servicio: `FilesystemCorpusLoader` es el único
  `TrustedCorpusLoader` de filesystem (`InMemoryCorpusLoader`
  es sembrado, sin walk del checkout); carga tareas,
  documentos y decisiones —no drafts como tales, milestones
  ni evidence—; HTTP alojado, MCP alojado, jobs y claims
  embudan por este corpus/servicio; `task_evidence_list` MCP
  pasa por la visibilidad de `get_task` más
  `FileEvidenceStore`, que ya rechaza `.evidence`/registro
  enlazados y mapea el error a `NotFound` sin rutas.
- **P1-2 — Milestones sin filtro en el export alojado.**
  `hosted_export` listaba los milestones activos directos
  del proyecto sin confinamiento: un `m-*.md` enlazado a un
  fichero exterior servía su marcador. Ahora se filtran con
  el mismo criterio (`milestones/` canónico dentro de la
  raíz); el control limpio sigue exportando milestones.
- **P3 — Ruta absoluta en el 500 de evidence.** Con el
  fichero de registro enlazado, `GET /api/tasks/:id/evidence`
  alojado respondía 500 con la ruta del servidor (sin
  contenido; la escritura seguía 503). Ahora, en el perfil
  alojado, un registro existente que no supera el criterio
  responde el **404 uniforme** `Task not found` con auditoría
  `traversal_denied` (el mismo que un `.evidence` escapado),
  y cualquier otro error del store alojado responde un
  mensaje uniforme sin rutas. Un registro ausente no es un
  escape: sigue cargando como sin evidencia (200). En local
  sin puerta no cambia nada.
- **Hardlink (residual declarado, P2 no bloqueante).** Un
  hardlink plantado dentro de la raíz hacia un fichero
  exterior retenido sigue pasando el criterio canónico: se
  observó servido en detalle/search y se deja declarado, no
  perseguido —plantarlo exige escritura previa en el FS del
  servidor, git no transporta hardlinks y un rechazo global
  por `nlink > 1` rompería hardlinks legítimos dentro de la
  raíz.

Controles positivos alojados verificados: corpus limpio con
`doc-1`, export limpio con milestones, subdirectorio real
nuevo creado por API (201) y evidence limpia (200); el
perfil local sin puerta sigue leyendo enlazados como hoy.

## Quinta corrección adversarial (cuarto orden: familia de registros, MCP y oráculo de artefactos)

La reverificación sobre `6da7933` cerró la cuarta ola pero reprodujo
tres hallazgos en costuras adyacentes que contradecían AC2:

- **F2 — `/api/project-file` alojado con `.evidence` de tarea no
  autorizada.** Un lector con permiso de fuente pero sin
  `ReadWorkItem` sobre `TASK-2` recibía 200 con su registro de
  evidencia; la lista de prefijos de registro de
  `hosted_project_file_allows` omitía `.evidence/`, `.locks/`,
  `milestones/`, `archive/milestones/`, `archive/drafts/` y
  `completed/`, y caía a la decisión source-level. Ahora la familia
  de directorios de registro es única y compartida
  (`record_store_dirs`): alimenta el guard del store y el gate de
  `project-file` (lectura y open-in-editor comparten
  `hosted_project_file_allows`), que además añade `.evidence`
  (su confinamiento de lectura/escritura sigue en sus handlers).
  Cualquier fichero bajo un
  directorio de registro sin dueño autorizado falla cerrado
  (404 uniforme), mientras los ficheros de tareas/documentos/
  decisiones autorizados siguen sirviéndose.
- **F1 — MCP alojado `task_evidence_list` derivaba `.evidence`
  de ancestros del fichero de tarea.** Recorría `file.ancestors()`
  buscando cualquier componente `tasks` sin límite de raíz: con un
  proyecto en `<base>/tasks/proj` servía `<base>/.evidence` de
  fuera de la raíz, y las tareas legacy en `backlog/completed/`
  no resolvían el store. Ahora `TrustedCorpusLoader` expone la
  raíz configurada del proyecto (`project_root`, implementada por
  `FilesystemCorpusLoader` y accesible en `HostedQueryService`),
  y `task_evidence_list` abre `ProjectContext::open` sobre esa
  raíz, confina `.evidence` y el registro con el mismo criterio
  canónico compartido (`dir_within_root`/`file_confined_to_root`,
  fallo cerrado en symlinks) y sirve también las tareas legacy
  `completed/` dentro de la raíz. Nunca sale de la raíz.
- **F3 — Oráculo de existencia de artefactos fuera de la raíz.**
  `artifact_state` aceptaba locators absolutos o con `..` y hacía
  `is_file()` sin confinar, de modo que el informe de evidencia
  exponía `available`/`not-available` según existiera una ruta del
  servidor exterior. Ahora resuelve solo dentro de la raíz canónica:
  rechaza locators absolutos y componentes `..` léxicamente antes
  de tocar el filesystem, inspecciona cada componente con
  `symlink_metadata` sin seguir symlinks y nunca hace `stat` de
  rutas exteriores (un locator fuera de raíz es siempre
  `not-available`, sin oráculo); los artefactos relativos internos
  siguen resolviendo `available`.

Controles positivos: fichero de tarea autorizado por `project-file`
(200), evidencia de tarea legacy `completed/` dentro de la raíz
servida por MCP, y artefacto relativo interno `available`.

## Límites declarados

- Sin sandbox remoto genérico dentro de Boards.
- El bundle React embebido renderiza Markdown en cliente; el
  alojado mitiga con CSP estricta, no reescribe el bundle.
- Contadores de cuota en proceso por gate (frontera de despliegue
  alojada compuesta aquí); sin almacén durable multiproceseo.
- La carga del corpus camina la raíz de fuente confiable del
  registro; los escapes por symlink se niegan en las costuras de
  lectura/escritura alojadas y almacenes probados aquí, incluido
  el retain canónico del loader de corpus y el export de
  milestones de la cuarta corrección.
- Hardlink plantado dentro de la raíz hacia un fichero exterior
  retenido: residual declarado en la cuarta corrección (el
  criterio canónico no lo distingue sin romper hardlinks
  legítimos internos).
