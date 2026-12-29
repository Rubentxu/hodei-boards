# Frontend heredado: procedencia y avisos

Los ficheros de este directorio (`index.html`, `chunk-sv6qq5ky.js`,
`chunk-t03whq8k.css`, `favicon-nj6r3f8v.png`) proceden del cliente React
original de Backlog.md fijado en `compat/oracle.lock` (commit
`236629be15381f6c3694026854d6e53441b2280c`, paquete 1.57.4, fuente
`src/web/` del snapshot), con dos excepciones acumuladas: desde HDB-58
el JS es un rebuild offline de esa misma fuente con el arreglo del campo
de responsable (el texto tecleado sin confirmar se perdía al guardar), y
desde HDB-59 con el arreglo de operabilidad del cliente (Escape en el
modal de creación y en el buscador, nombres accesibles en formularios,
`data-testid` estables, herramientas WebMCP defensivas, descarga y copia
de rutas en el navegador en vez del editor del servidor, y revisión y
perfil desde `GET /api/capabilities` en Ajustes; véase «Procedencia
verificable» y «Convención de `data-testid`»), y desde HDB-60 con la
papelera de la GUI (vista de archivados con restaurar y borrar para
tareas, documentos y decisiones) y el diálogo de confirmación propio
`ConfirmDialog` en lugar del `window.confirm` nativo al archivar y
borrar, y desde HDB-61 con la coordinación visible en el detalle de tarea
(sección «Coordination»: elegibilidad legible —estado del claim, titular,
generación, vencimiento, razones y condición de reanudación—, acciones
claim/renew/release con actor local persistido y diálogo propio para
liberar, evidencia por criterio sin cambiar el estado de la tarea y botón
para copiar la cápsula de contexto), y desde HDB-62 con la vista
«My work» (mi trabajo y consultas guardadas: el trabajo del actor
local compartido —la misma clave `hodei-local-actor` de la sección
Coordination— desde `GET /api/work/my-work`, con apertura del detalle
de la tarea desde cada entrada; las saved queries —listar, ejecutar,
guardar y borrar con `ConfirmDialog`— sobre `/api/work/saved-queries`;
sin actor no se llama a la API y la vista explica qué mostrará; el
Overview del workspace enlaza el My work de cada proyecto bajo
`/projects/{id}` con el mismo componente). El CSS y el favicon siguen siendo
byte a byte los del artefacto fijado. El binario Rust los embebe con
`include_bytes!` (véase `src/interfaces/web_assets.rs`) y los sirve sin
descargas en tiempo de ejecución: el CSS lleva las fuentes Geist como
`data:` URI y el JS solo llama a la API local relativa (`/api/*`, `/ws`).

Este frontend es **transitorio**: es la interfaz heredada tal cual, sin
reescribir en Rust/WASM. Declararlo así forma parte del corte PAR-14
(HDB-20); la navegación workspace multiproyecto es PAR-17 y los recorridos
de mantenimiento son PAR-21.

## Licencia del frontend (MIT)

Copyright (c) 2025 Backlog.md

Permission is hereby granted, free of charge, to any person obtaining a
copy of this software and associated documentation files (the
"Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish,
distribute, sublicense, and/or sell copies of the Software, and to
permit persons to whom the Software is furnished to do so, subject to
the following conditions:

The above copyright notice and this permission notice shall be included
in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

## Fuentes Geist (SIL Open Font License 1.1)

Las fuentes Geist Variable y Geist Mono Variable empaquetadas en el CSS
(`src/web/fonts/` del snapshot) son Copyright 2026 The Geist Project
Authors (https://github.com/vercel/geist-font) y se distribuyen bajo la
SIL Open Font License, Version 1.1: uso, copia y redistribución libre
incluidos en este producto, sin vender la fuente por sí misma ni usar
los nombres reservados en derivados. El texto completo de la OFL-1.1
viaja con la fuente en el snapshot fijado (`src/web/fonts/OFL.txt`) y se
conserva en el checkout del oráculo referenciado por `compat/oracle.lock`.

## Procedencia verificable

- El recibo `compat/evidence/hdb-20/receipt.json` registra los SHA-256 de
  cada asset embebido. Hasta HDB-20 el JS embebido era byte a byte el
  que sirve el oráculo fijado; desde HDB-58 el recibo distingue: el CSS
  y el favicon siguen coincidiendo con el oráculo, y el JS difiere por
  los arreglos de HDB-58, HDB-59, HDB-60 y HDB-61 (abajo).
- Un rebuild offline desde el snapshot (`bun scripts/build.ts` con
  `BACKLOG_BUILD_OUTDIR`, Bun 1.3.13 y el `node_modules` del checkout)
  reproduce el CSS y el favicon byte a byte; el JS difiere solo en la
  constante de plataforma que el build compilado del oráculo pliega
  (`process.platform === "win32"` -> `false`) y en el sufijo hash del
  nombre de chunk. Sin efecto en el navegador: la ruta de Windows solo
  se evalúa cuando existe `process`, que no ocurre en el cliente web.
  Por eso hasta HDB-20 el bundle servido era el artefacto del oráculo
  fijado, no el rebuild intermedio.
- HDB-58: sobre esa fuente fijada se aplicó el arreglo mínimo del
  cliente (confirmar el texto del campo de responsable al salir del
  campo y ofrecer como sugerencias los assignees del corpus ya cargado)
  y se reconstruyó el bundle con la misma receta; el JS resultante
  (`chunk-mpwfvwn8.js`) fue el servido desde entonces. Frente al artefacto
  del oráculo difiere en ese arreglo, en la constante de plataforma de
  arriba y en el sufijo hash. El CSS servido conserva su nombre
  `chunk-t03whq8k.css` porque su contenido no cambia.
- HDB-59: sobre la misma fuente (ya con el arreglo de HDB-58) se aplicó
  el arreglo de operabilidad del cliente en `src/web` del oráculo y se
  reconstruyó el bundle con la misma receta; el JS resultante
  (`chunk-tz4w3dz3.js`) fue el servido hasta HDB-60. Frente al artefacto del
  oráculo difiere en los arreglos de HDB-58 y HDB-59, en la constante de
  plataforma de arriba y en el sufijo hash. El CSS servido conserva su
  nombre `chunk-t03whq8k.css` porque su contenido no cambia (el rebuild
  lo reproduce byte a byte con otro sufijo hash, como en HDB-58).
- HDB-60: sobre la misma fuente (ya con los arreglos de HDB-58 y HDB-59)
  se aplicó la papelera de la GUI en `src/web` del oráculo (vista
  `ArchivedPage` de archivados por tipo con restaurar y borrar, enlace
  `archived-open` en el sidebar, y el componente genérico
  `ConfirmDialog` —diálogo propio accesible con Escape— en lugar del
  `window.confirm` nativo al archivar tarea, documento y decisión y al
  borrar desde la papelera) y se reconstruyó el bundle con la misma
  receta; el JS resultante (`chunk-1fgv2a52.js`) es el servido desde
  entonces. Frente al artefacto del oráculo difiere en los arreglos de
  HDB-58, HDB-59 y HDB-60, en la constante de plataforma de arriba y en
  el sufijo hash. El CSS servido conserva su nombre
  `chunk-t03whq8k.css` porque su contenido no cambia: el rebuild de
  HDB-60 lo reproduce byte a byte (SHA-256 idéntico), así que los
  estilos nuevos reutilizan utilidades ya presentes en el CSS fijado.
- HDB-61: sobre la misma fuente (ya con los arreglos de HDB-58, HDB-59 y
  HDB-60) se aplicó la coordinación visible en el detalle en `src/web` del
  oráculo (componente `TaskCoordination` en la sección «Coordination» del
  detalle de tarea: lectura de `GET /api/tasks/{id}/eligibility` con el actor
  local —`claimState`, titular, generación, vencimiento, `eligible`, razones
  legibles y `resumeCondition`—, acciones `claim`/`renew`/`release` del
  perfil local con el actor editable persistido en `localStorage` (patrón
  «Actor local» de `/hodei/changes`, clave `hodei-local-actor`), errores del
  backend visibles y descartables y `ConfirmDialog` para liberar; evidencia
  por criterio —listar `GET /api/tasks/{id}/evidence` y añadir soporte
  declarado `POST /api/tasks/{id}/evidence` sin cambiar el estado— y botón
  para copiar la cápsula de contexto de `GET /api/tasks/{id}/context` (el
  mismo contenido que la CLI `context`) con confirmación visible y resumen
  mínimo) y se reconstruyó el bundle con la misma receta; el JS resultante
  (`chunk-xptqq6s8.js`) es el servido desde entonces. Frente al artefacto del
  oráculo difiere en los arreglos de HDB-58, HDB-59, HDB-60 y HDB-61, en la
  constante de plataforma de arriba y en el sufijo hash. El CSS servido
  conserva su nombre `chunk-t03whq8k.css` porque su contenido no cambia: el
  rebuild de HDB-61 lo reproduce byte a byte (SHA-256 idéntico), así que los
  estilos nuevos reutilizan utilidades ya presentes en el CSS fijado.
- HDB-62: sobre la misma fuente (ya con los arreglos de HDB-58 a HDB-61)
  se aplicó la vista «My work» en `src/web` del oráculo (componente
  `MyWorkPage` en la ruta `/my-work` del proyecto, con el actor local
  compartido extraído a `src/web/lib/local-actor.ts` —misma clave
  `hodei-local-actor` que la sección Coordination de HDB-61, sin
  identidad segunda—: lectura de `GET /api/work/my-work` solo con actor
  no vacío, con estado vacío explicativo y sin llamar a la API cuando
  el actor está vacío, y apertura del detalle de la tarea de cada
  entrada por su ruta interna; saved queries —listar
  `GET /api/work/saved-queries`, ejecutar
  `GET /api/work/saved-queries/{id}/execute`, guardar
  `POST /api/work/saved-queries` y borrar con `ConfirmDialog`— y enlace
  por proyecto desde el Overview del workspace a
  `/projects/{id}/my-work`, el mismo componente sin estado ni
  contadores duplicados) y se reconstruyó el bundle con la misma
  receta; el JS resultante (`chunk-8djjfqqx.js`) es el servido desde
  entonces. Frente al artefacto del oráculo difiere en los arreglos de
  HDB-58 a HDB-62, en la constante de plataforma de arriba y en el
  sufijo hash. El CSS servido conserva su nombre
  `chunk-t03whq8k.css` porque su contenido no cambia: el rebuild de
  HDB-62 lo reproduce byte a byte (SHA-256 idéntico), así que los
  estilos nuevos reutilizan utilidades ya presentes en el CSS fijado.

## Receta de rebuild (HDB-58/HDB-59/HDB-60/HDB-61/HDB-62)

Desde el checkout del oráculo (rama con los arreglos del cliente, con su
`node_modules` presente o enlazado), sin red:

```sh
BACKLOG_BUILD_OUTDIR=<salida> bun scripts/build.ts   # Bun 1.3.13
```

La salida contiene el JS y el CSS troceados por hash, el favicon y
`web/index.html`. Se copian al producto solo tres cosas: el JS nuevo con
su nombre hasheado a `crates/hodei-boards/assets/web/`, la referencia
`src` de ese JS en `index.html` (el resto de la cáscara servida no se
toca) y el nombre en `src/interfaces/web_assets.rs`. El CSS y el favicon
del rebuild coinciden byte a byte con los fijados (mismo SHA-256), así
que conservan su nombre servido. El recibo `hdb-20` se actualiza con el
SHA-256 y el tamaño del JS nuevo en `embedded` y `candidate_served`
(`byte_identical: false` con nota), igual que en HDB-58.

## Convención de `data-testid` (HDB-59)

Los `data-testid` son nombres estables en kebab-case con la forma
`<area>-<accion>` (por ejemplo `task-save`, `global-search-open`), nunca
ids generados por React (`_r_*`). Localizan las acciones principales para
tests de navegador y agentes sin depender del texto visible ni del idioma.
La página de cambios (`assets/hodei/changes.html`) espeja sus ids
estables existentes: el `data-testid` vale igual que el `id`
(`actor`, `reload`, `redo`, `apply`, `summary`, `items`,
`hodei-change-app`) y los elementos dinámicos usan `change-item`,
`change-item-draft` y `change-item-save-draft`.

En la GUI principal están, entre otros: `global-search-open`,
`global-search-input`, `global-search-dialog`, `task-create-open`,
`task-create-dialog`, `task-save`, `task-cancel-edit`, `task-edit-open`,
`task-close`, `task-more-actions`, `task-filter-open`,
`task-search-input`, `draft-create-open`, `cleanup-open`,
`cleanup-dialog`, `cleanup-execute`, `milestone-dialog`, `settings-save`,
`settings-cancel`, `settings-revision`, `settings-profile`,
`settings-version`, `settings-serving-profile`, `file-download`,
`file-copy-path` y `record-download`.

Con HDB-60 se añaden `archived-open` (enlace del sidebar), `archived-page`,
`trash-tab-task`, `trash-tab-document` y `trash-tab-decision`, las filas
`trash-task-item`, `trash-document-item` y `trash-decision-item` con sus
botones `trash-task-restore`, `trash-task-delete`, `trash-document-restore`,
`trash-document-delete`, `trash-decision-restore` y
`trash-decision-delete`, `trash-retry`, y los diálogos de confirmación
`task-archive-confirm`, `document-archive-confirm`,
`decision-archive-confirm` y `trash-delete-confirm`, cada uno con sus
sufijos `-dialog`, `-confirm` y `-cancel` (el componente genérico
`ConfirmDialog`).

Con HDB-61 se añaden `task-coordination`, el actor `coordination-actor`,
`coordination-claim-state`, `coordination-eligible`, `coordination-holder`,
`coordination-generation`, `coordination-lease-expires`,
`coordination-reasons`, `coordination-resume`, las acciones
`coordination-claim`, `coordination-renew` y `coordination-release` (con el
`ConfirmDialog` `coordination-release-confirm` y sus sufijos `-dialog`,
`-confirm` y `-cancel`), el error `coordination-error` con
`coordination-error-dismiss` y `coordination-error-retry`,
`coordination-loading`, los grupos `coordination-evidence-group` e
`historical` `coordination-evidence-historical` con sus filas
`coordination-evidence-item` y el vacío `coordination-evidence-empty`, el
formulario `evidence-criterion-select`, `evidence-method`, `evidence-result`,
`evidence-knowledge`, `evidence-note`, `evidence-add` y su confirmación
`evidence-added`, y la copia `coordination-copy-context` con su resumen
`coordination-context-copied`.

Con HDB-62 se añaden `my-work-open` (enlace del sidebar),
`workspace-my-work-open` (enlace por proyecto del Overview),
`my-work-page`, el actor `my-work-actor` con `my-work-refresh`, los
estados `my-work-no-actor`, `my-work-loading`, `my-work-empty` y
`my-work-error` (con `my-work-error-retry` y `my-work-error-dismiss`),
las filas `my-work-item`, la sección `saved-queries-section` con
`saved-queries-loading`, `saved-query-error` (con
`saved-query-error-retry` y `saved-query-error-dismiss`),
`saved-query-empty` y las filas `saved-query-item` con
`saved-query-execute` y `saved-query-delete` (con el `ConfirmDialog`
`saved-query-delete-confirm` y sus sufijos `-dialog`, `-confirm` y
`-cancel`), el panel `saved-query-results` con
`saved-query-result-item` y `saved-query-results-empty`, el formulario
`saved-query-form` con `saved-query-title`, `saved-query-id`,
`saved-query-status`, `saved-query-text` y `saved-query-save`, y las
confirmaciones `saved-query-saved` y `saved-query-deleted`.

## WebMCP en el navegador (HDB-59)

Si el navegador expone `navigator.modelContext`, el cliente registra las
herramientas `create_task`, `search_tasks` y `update_task_status` sobre
el mismo `apiClient` de la GUI (`src/web/lib/webmcp.ts` del oráculo). La
forma exacta de la API WebMCP no es verificable en este entorno (ningún
navegador disponible la expone), así que el adaptador es defensivo y
mínimo: usa `registerTool` si existe y si no `registerTools`, ignora los
registros rechazados uno a uno y es un no-op en navegadores sin WebMCP.
Ningún backend cambia por esto.

El catálogo de capacidades de HDB-89 (`capabilities discover|describe`,
las herramientas MCP `capabilities_discover`/`capabilities_describe` y
`GET /api/capabilities/discover|describe`) mapea estas tres herramientas
a las capacidades `task.create`, `task.search` y `task.edit` (en WebMCP,
`task.edit` expone solo el cambio de estado). El resto de capacidades
esta ausente en la superficie WebMCP y asi se anuncia: ausente nunca se
confunde con denegado. El bundle no cambia por esto.

## Ola A HDB-63/64/65 (rebuild desde la cadena hdb-wave-a del oráculo)

El bundle servido (`chunk-jqhdfbsp.js`) se reconstruyó una sola vez desde la
cadena `hdb-wave-a` del snapshot (base `hdb-62-mi-trabajo` + HDB-64 + HDB-65
+ HDB-63): asistente inicial con nombres accesibles y `data-testid` `init-*`
en sus 4 pasos y jerarquía de encabezados sin saltos (HDB-63); `ConfirmDialog`
con testids derivados `-cancel`/`-confirm`/`-dialog` sin duplicados y los
`window.confirm` residuales migrados a diálogo propio (HDB-64); vista
`route-not-found` con enlace a Tasks ante rutas desconocidas (HDB-65, con el
backend de HDB-65 en el producto). CSS y favicon quedan byte a byte idénticos
a los fijados; el recibo `hdb-20` registra la divergencia con el oráculo.

## Papelera completa HDB-66 (rebuild desde la rama hdb-66-papelera del oráculo)

El bundle servido (`chunk-sv6qq5ky.js`) se reconstruyó desde la rama
`hdb-66-papelera` del snapshot (base `hdb-wave-a` + HDB-66): la vista de
archivados gana la pestaña de hitos (`trash-tab-milestone`, filas
`trash-milestone-item`) con Restaurar por hito tras `ConfirmDialog` propio
(base `trash-milestone-restore` y derivados `-dialog`/`-cancel`/`-confirm`,
HDB-64) y Borrar permanente reutilizando el `DELETE` existente de hitos; el
contador «Archived» del lateral suma también los hitos archivados. En el
producto, `POST /api/milestones/{id}/restore` espeja al de tareas con el mismo
error estructurado (`{error}` con 404 si no existe y 400 si no está
archivado). CSS y favicon quedan byte a byte idénticos a los fijados; el
recibo `hdb-20` registra la divergencia con el oráculo.

## Reconstrucción reproducible y serie de parches (HDB-229)

Para que el cliente modificado no dependa de una rama externa ni de editar
código minificado, las fuentes exactas aplicadas sobre el oráculo fijado en
`compat/oracle.lock` (`236629be15381f6c3694026854d6e53441b2280c`, versión
`1.57.4`) se conservan como 10 parches ordenados en
[`patches/`](patches/), generados con `git format-patch` desde la cadena
`hdb-wave-a` (`1c5a39cef456687db6bad428ab5312da5b43b7d8`, árbol idéntico a
`hdb-66-papelera` `406eadb8`):

| Orden | Tarea | Commit oráculo | Parche | Propósito |
| --- | --- | --- | --- | --- |
| 0001 | HDB-58 | `a893e772` | `0001-fix-web-que-el-responsable-tecleado-no-se-pierda-al-.patch` | Conservar responsable tecleado en `ChipInput` al perder foco y sugerir assignees en `TaskDetails`. |
| 0002 | HDB-59 | `b684e139` | `0002-fix-web-operabilidad-del-cliente-fijado-HDB-59.patch` | Escape en modales/buscador, nombres accesibles, `data-testid` estables, `FileActions` en navegador, revisión/perfil en Ajustes y adaptador defensivo WebMCP (`src/web/lib/webmcp.ts`). |
| 0003 | HDB-59 | `5453e77a` | `0003-fix-web-que-la-descarga-conserve-la-extension-del-fi.patch` | Conservar extensión original al descargar ficheros (`markdownDownloadName`). |
| 0004 | HDB-60 | `adc6c552` | `0004-feat-web-papelera-en-la-GUI-y-confirmacion-propia-HD.patch` | Papelera de archivados (`ArchivedPage`) para tareas, documentos y decisiones, y `ConfirmDialog` en lugar de `window.confirm`. |
| 0005 | HDB-61 | `2fa89c1f` | `0005-feat-web-coordinacion-visible-en-el-detalle-de-tarea.patch` | Sección «Coordination» (`TaskCoordination`): elegibilidad, claim/renew/release con actor local, evidencia por criterio y copia de cápsula de contexto. |
| 0006 | HDB-62 | `ca89cea5` | `0006-feat-web-mi-trabajo-y-consultas-guardadas-en-la-GUI-.patch` | Vista «My work» (`MyWorkPage`), actor local compartido (`src/web/lib/local-actor.ts`) y consultas guardadas (`/api/work/saved-queries`). |
| 0007 | HDB-64 | `ca466c60` | `0007-fix-web-identidad-unica-en-las-confirmaciones-y-dial.patch` | Identidad única en `ConfirmDialog` (`-dialog`/`-cancel`/`-confirm`) y migración de `window.confirm` residuales. |
| 0008 | HDB-65 | `74508797` | `0008-feat-web-pagina-de-no-encontrado-ante-rutas-desconoc.patch` | Página `route-not-found` ante rutas desconocidas y despertar del asistente inicial. |
| 0009 | HDB-63 | `53c62847` | `0009-feat-web-asistente-inicial-accesible-y-jerarquia-de-.patch` | Asistente inicial accesible (`init-*`) y jerarquía de encabezados sin saltos. |
| 0010 | HDB-66 | `1c5a39ce` | `0010-feat-web-pestana-de-hitos-en-la-papelera-con-restaur.patch` | Pestaña de hitos en la papelera (`trash-tab-milestone`) con restaurar/borrar y contador «Archived» en el lateral. |

### Verificación y manifiesto

El script [`scripts/rebuild_web_bundle.py`](../../../../scripts/rebuild_web_bundle.py)
extrae `compat/oracle.lock` en un directorio temporal limpio (sin modificar el
checkout del oráculo), aplica los parches `0001..0010` en orden, ejecuta
`bun scripts/build.ts` offline con el `node_modules` del oráculo, normaliza
`web/index.html` a las rutas declaradas en `src/interfaces/web_assets.rs` y
verifica byte a byte contra los ficheros embebidos:

```sh
python3 scripts/rebuild_web_bundle.py --out-manifest crates/hodei-boards/assets/web/manifest.json
```

El manifiesto determinista [`manifest.json`](manifest.json) (Bun `1.3.13`,
sin marcas de tiempo) registra los bytes y SHA-256 de cada recurso servido:

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | --- | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 423 123 | `b5ffff3fe7e536d6d35d5a06d4070422e339266b80bb58d94896645287b2d747` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 346 720 | `05d1eb054f9f4a864b93129fb71d5b51f74f080af2aff667cbeabf65e86376f1` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

### Diferencias justificadas respecto al oráculo sin modificar

- **JS (`chunk-sv6qq5ky.js` frente a `chunk-x36h4g4n.js`):** +46 868 bytes
  (7 423 123 frente a 7 376 255). Corresponde íntegramente a los parches
  `0001..0010` (HDB-58 a HDB-66, incluidos papelera/hitos y WebMCP defensivo),
  más el plegado de `process.platform === "win32"` por Bun al compilar en
  Linux y el sufijo hash del chunk asignado por Bun.
- **`index.html`:** Bun emite rutas relativas `../` y el sufijo hash de cada
  compilación; al normalizarlas a las constantes de `src/interfaces/web_assets.rs`
  el fichero coincide byte a byte (4 351 bytes).
- **CSS y favicon:** coinciden byte a byte con el oráculo fijado.
- **Páginas auxiliares de Hodei (`assets/hodei/`):** `changes.html` (1 921 B),
  `changes.js` (8 260 B), `projects.html` (2 702 B) y `projects.js` (10 599 B)
  se sirven aparte desde `src/interfaces/local_api.rs`; no forman parte de este
  bundle React, pero sus huellas se registran en `separate_hodei_assets` del
  manifiesto.
