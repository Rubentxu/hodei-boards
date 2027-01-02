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

MIT License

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
viaja con la fuente en el snapshot fijado (`src/web/fonts/OFL.txt`), se
conserva byte a byte en [`Geist-OFL.txt`](Geist-OFL.txt) de este directorio
(SHA-256 `021caa749f89fecd7c2e40a50499de29e84d2bc19251659b47d499c2fbfffc17`),
embebido en el binario y servido en `/legal/Geist-OFL.txt`, incluido en la
descarga (exportación estática e instalación) y visible en Ajustes →
About (HDB-277). El CSS servido también lleva la OFL completa en su
comentario inicial, preservado por el build.

## Fuente Inter del marco Studio (SIL Open Font License 1.1)

Desde el parche `0019` (HDB-309) el CSS servido incrusta una tercera fuente:
la misma Inter `woff2` que el `@font-face` del HTML del prototipo del kit
externo R9 (`referencia/Hodei-Boards-Studio-Montanas.html` de
`Hodei-Boards-Studio-R9.zip`, fuera del bundle), extraída de su DATA URI
(49 084 bytes, SHA-256
`547e20084dd8c790810ed9d511253308763e1843eaf701fcb2119e6f317074fc`) y declarada
en `src/web/styles/studio-navigation.css` con la misma declaración del
prototipo (sin rango de peso), como DATA URI. Solo el marco la usa (rail y
botón Menú móvil declaran `Inter, Arial, sans-serif`); el resto de la
aplicación sigue con Geist. Antes de HDB-309 el marco no declaraba ningún
`@font-face` para Inter y Chromium resolvía la fuente del sistema operativo,
cuyo raster de glifos divergía del prototipo en el mismo navegador.

Inter es Copyright The Inter Project Authors (rsms,
<https://github.com/rsms/inter>) y se distribuye bajo la SIL Open Font
License, Version 1.1: se permite usarla, copiarla y redistribuirla incluido
en este producto (también embebida), sin vender la fuente por sí misma, sin
usar los nombres reservados en derivados y acompañando este aviso de
procedencia. El texto completo de la OFL-1.1 se conserva con la fuente del
proyecto Inter; esta sección registra procedencia, huella y licencia de la
copia embebida.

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
`1.57.4`) se conservan como 20 parches ordenados en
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
| 0011 | HDB-234 | — | `0011-feat-web-navegacion-studio-con-paisaje-original-HDB.patch` | Navegación Studio con paisaje original (rail nocturno, sol y montañas SVG decorativos, toggle accesible). |
| 0012 | HDB-237 | `9f09a7c` | `0012-feat-web-densidad-movimiento-teclado-y-dependencias-HDB.patch` | Densidad de tablero/lista, movimiento por teclado y badge de dependencias. |
| 0013 | HDB-244 | — | `0013-fix-a11y-studio-teclado-ampliacion-lector-HDB-244.patch` | Teclado, ampliación al 200 %, lector de pantalla y avisos en Studio. |
| 0014 | HDB-277 | `7174497` | `0014-feat-web-acerca-de-con-licencias-HDB-277.patch` | Sección About en Ajustes: MIT de Backlog.md, OFL completa de Geist y avisos transitivos del grafo JS (`src/web/lib/legal-notices.ts`). |
| 0015 | HDB-309 | — | `0015-feat-web-marco-studio-completo-HDB-309.patch` | Marco Studio completo (R9-02): rail azul noche a ras de 234 px, marca Hodei Boards, selector de proyecto, 18 destinos en el orden de la referencia con iconos Lucide (ISC), paisaje decorativo, pie con actor local compartido, menú móvil y destinos declarados para las pantallas de tareas R9 posteriores. |
| 0016 | HDB-309 | — | `0016-fix-web-resaltado-destinos-y-pie-HDB-309.patch` | Corrección del marco tras la evidencia R9-02: el resaltado de destino sigue solo a `aria-current` (la clase `active` del router ya no tiñe Preguntas), el fondo activo del pie usa el mismo `#303a59` y la cabecera móvil Studio es blanca. |
| 0017 | HDB-309 | — | `0017-fix-web-raster-de-texto-del-marco-HDB-309.patch` | Igualación del raster de texto del marco al prototipo (mismo Chromium): smoothing y ligaduras por defecto del prototipo, `aria-current` falso explícito para que el router no tiña el destino Preguntas, interlineados de marca/grupos y sangría del botón Menú móvil. |
| 0018 | HDB-309 | — | `0018-fix-web-corrige-el-padding-superior-del-boton-Menu-movil-a-10px-HDB-309.patch` | Corrección móvil R9-02: la cabecera móvil Studio pasa de `pt-2` (8 px) a `pt-2.5` (10 px), el padding superior del prototipo (`#topbar`), sin tocar parches ya evidenciados. |
| 0019 | HDB-309 | — | `0019-fix-web-embebe-la-Inter-del-prototipo-en-el-marco-Studio-HDB-309.patch` | Embebe en el CSS del marco la misma Inter woff2 (DATA URI) que el `@font-face` del prototipo del kit R9, con la misma declaración (sin rango de peso): el candidato resolvía Inter desde la fuente del sistema y el raster de glifos del marco divergía del prototipo en el mismo Chromium. Procedencia OFL en la sección «Fuente Inter» de este aviso. |
| 0020 | HDB-309 | — | `0020-fix-web-iguala-el-boton-Menu-movil-y-el-pie-a-720-HDB-309.patch` | Igualación exacta móvil y pie a 720 (R9-02): la cabecera móvil Studio pasa de `padding-left: 12px` a `2vw` (el `padding: 10px 2vw` de `#topbar`), el botón Menú pierde `h-9 px-2` (alto automático) y su clase declara el `padding: 8px 11px`, el borde de 1 px transparente (`.flat`) y el `line-height: 1.45` del prototipo, y el `padding-block: 6px` del ítem del pie baja de la banda 640–1000 a solo 780–910 px (base 8 px), como en el prototipo. |


## Marco Studio completo (HDB-309 / R9-02)

El parche `0015` entrega solo el marco (frame): tokens, rutas y navegación
completa con el paisaje original. El rail pasa a ocupar 234 px a ras (sin
relleno ni radio externos cuando el marco Studio está activo), con la marca
«Hodei Boards» (nube Lucide), la barra azul noche `#161e34`, el selector de
proyecto («Proyecto activo», `studio-project-select`), los 18 destinos de la
referencia en su orden (Cartera, Biblioteca y Mi trabajo; grupo «PROYECTO
ACTIVO» con selector y Tareas, Planificación, Preguntas, Borradores,
Documentos y Decisiones; grupo «COORDINACIÓN» con Agentes, Recetas y
relevos, Ejecuciones, Revisiones, Sincronización, Estadísticas, Archivo y
Ajustes), el sol y las montañas SVG decorativos (`aria-hidden`, fuera del
orden de tabulación) y el pie con Recorridos y el actor local
(`studio-actor-select`, misma clave `hodei-local-actor` que Coordinación y
Mi trabajo). Los iconos de navegación son trazos Lucide (licencia ISC)
copiados del prototipo; el resto del grafo JS no cambia.

Rutas: cada destino abre su pantalla real existente (Cartera al overview del
workspace o a la home del proyecto, Tareas con la disposición recordada,
Planificación, Preguntas con el filtro de feedback, Borradores, Documentos,
Decisiones, Mi trabajo, Estadísticas, Archivo y Ajustes) o una vista
declarada (`StudioDeclaredView`) que nombra la tarea R9 responsable
(Biblioteca R9-12, Agentes R9-18, Revisiones R9-20, Recetas y relevos R9-21,
Ejecuciones R9-22, Sincronización R9-23 y Recorridos R9-26) sin simularla.
Ninguna ruta antigua se pierde: el modo clásico (preferencia Studio
desactivada) conserva su lista y todos los destinos clásicos siguen
presentes en el marco. En el rail del marco no hay campo de búsqueda (Ctrl+K
sigue abriendo el buscador; la cabecera con búsqueda es R9-03) y los toggles
de tema y de marco viven compactos en la fila de marca. El menú móvil abre
el mismo rail como drawer con botón «Menú» y devuelve el foco al cerrarlo.

### Verificación y manifiesto

El script [`scripts/rebuild_web_bundle.py`](../../../../scripts/rebuild_web_bundle.py)
extrae `compat/oracle.lock` en un directorio temporal limpio (sin modificar el
checkout del oráculo), aplica los parches `0001..0020` en orden, ejecuta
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
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 886 892 | `cfe9d5812746cf1de3efbd3c4b3864d684612bfbad2c36c836ba4bb12da54806` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 451 954 | `a56bce6cb19e20cbbe0ae25666632b2f07e50762e4ea26e24b8eb9245c858fee` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

### Diferencias justificadas respecto al oráculo sin modificar

- **JS (`chunk-sv6qq5ky.js` frente a `chunk-x36h4g4n.js`):** +510 637 bytes
  (7 886 892 frente a 7 376 255). Corresponde íntegramente a los parches
  `0001..0171` (HDB-58 a HDB-66, Studio, accesibilidad, WebMCP defensivo, About de licencias, marco completo de HDB-309 y sus correcciones de resaltado, raster, padding móvil, fuente Inter embebida e igualación exacta móvil/pie),
  más el plegado de `process.platform === "win32"` por Bun al compilar en
  Linux y el sufijo hash del chunk asignado por Bun.
- **`index.html`:** Bun emite rutas relativas `../` y el sufijo hash de cada
  compilación; al normalizarlas a las constantes de `src/interfaces/web_assets.rs`
  el fichero coincide byte a byte (4 351 bytes).
- **CSS:** difiere del fijado en las utilidades nuevas que usa la sección
  About del parche `0014` (`whitespace-pre-wrap`, `break-words`, `max-h-96`,
  `overflow-auto` en los bloques de texto) y en los estilos de navegación
  Studio de los parches `0011`, `0013` y `0015` (rail nocturno, marco a ras y
  destinos del frame; +5 193 bytes sobre el CSS servido de la serie
  `0001..0014`), en la regla `pt-2.5` del parche `0018` (+46 bytes) y en la
  Inter embebida como DATA URI del parche `0019` (+65 556 bytes sobre el CSS
  de la serie `0001..0018`; véase «Fuente Inter») y la igualación móvil/pie
  del parche `0020` (+166 bytes netos sobre el CSS de la serie `0001..0019`).
  El favicon coincide byte a
  byte con el oráculo fijado.
- **Páginas auxiliares de Hodei (`assets/hodei/`):** `changes.html` (6 870 B),
  `changes.js` (43 221 B), `projects.html` (3 983 B) y `projects.js` (19 648 B)
  se sirven aparte desde `src/interfaces/local_api.rs`; no forman parte de este
  bundle React, pero sus huellas se registran en `separate_hodei_assets` del
  manifiesto.


## Superficie de colección Studio (HDB-311 / R9-04)

Los parches `0021` a `0030` entregan la superficie de colección y la
tarjeta compartida sin duplicar el motor: con la navegación Studio activa, la
página de tareas muestra el título del proyecto con su contador, el botón
«Nueva tarea», las pestañas Tablero/Lista (con Flujo, Multiproyecto,
Listas para empezar, Filtros y Vistas declarados o funcionales según su
tarea R9), la fila de resumen («N visibles · M completadas», limpiar
filtros, acciones sobre la selección y seleccionar visibles), las
columnas por estado configurado con contador y alta, y una única tarjeta
compartida entre tablero y lista (checkbox de selección, ID, prioridad,
título, píldora de etiqueta o prioridad con su aviso de bloqueo, progreso
de criterios «hechos/total», responsable y avatar). En móvil las columnas
se apilan. El icono «Move» accesible de cada tarjeta y su panel (cambio
de estado y reorden por teclado) se conservan en ambas disposiciones, y
los movimientos usan las operaciones existentes (`moveTasks` /
`reorderTask`); un rechazo del servidor no actualiza la tarea y muestra
su causa. La presentación clásica queda intacta cuando la preferencia
Studio está desactivada. La superficie reutiliza la misma fuente Inter
embebida por el parche `0019` (sin declarar ninguna otra) y no añade
paquetes al grafo JS. Los estilos viven en
`src/web/styles/studio-board.css`; las métricas y colores siguen el
prototipo del kit externo R9 (`referencia/Hodei-Boards-Studio-Montanas.html`,
fuera del bundle) y Rust conserva la autoridad de estados, orden y datos.

Rebuild desde la raíz del repo del producto (en un worktree bajo
`lab/worktrees/`, el checkout del oráculo puede no resolverse solo y hay
que pasarlo explícito):

```sh
python3 scripts/rebuild_web_bundle.py --oracle <checkout-oraculo> --write-assets --out-manifest crates/hodei-boards/assets/web/manifest.json
```

Con la serie `0001..0030`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | --- | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 550 270 | `88c2f395509b37c017e24737a1b8d7cb4d28b09db56bc8b89df93e6a49e12bdb` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 451 954 | `a56bce6cb19e20cbbe0ae25666632b2f07e50762e4ea26e24b8eb9245c858fee` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 174 015 bytes sobre la referencia fijada (7 550 270 frente a
7 376 255), correspondientes a la serie completa `0001..0030`; el CSS
crece 7 566 bytes sobre la serie de HDB-309 (439 301 frente a 431 735)
por `studio-board.css` y la fila de resumen compartida.

## Marco de ficha Studio (HDB-314 / R9-07)

Los parches `0031` a `0037` entregan el marco de ficha sobre la superficie
de colección de HDB-311 sin duplicar el motor: con la navegación Studio
activa, abrir una tarea o crear una («Nueva tarea», «Nuevo borrador»)
muestra una hoja ancha (`min(980px, 100%)`, cabecera fija con
«CLAVE · Proyecto» y «Cerrar», pie fijo con Descartar, Archivar, Pasar a
borrador y Guardar) sobre el tablero atenuado. El título es editable con
su píldora de revisión (huella real del fichero), el aviso «Esc conserva
la edición en esta pestaña» y el botón «Proponer cambio» reservado a
R9-20. Hay cinco pestañas: Detalle es el formulario entregado (estado,
responsable, prioridad, hito, fecha límite y etiquetas en rejilla,
descripción y criterios de aceptación con su contador), Relaciones
entrega la creación de subtareas al guardar y reserva dependencias,
documentos y adjuntos para R9-09, y Ejecución (R9-08), Conversación
(R9-10) y Expediente (R9-11) son espacios reservados nombrados. La
edición es un borrador hasta Guardar: Escape, el fondo y «Cerrar»
conservan la edición en la pestaña para reabrirla, «Descartar» pide
confirmación explícita, y guardar con la revisión cambiada muestra el
conflicto sin sobrescribir (con descarga de la edición y refresco),
recuperando el foco al elemento que abrió la ficha. Sin la preferencia
Studio, la ficha y la creación clásicas quedan intactas. La hoja
reutiliza la Inter embebida por el parche `0019` (sin declarar ninguna
otra) y no añade paquetes al grafo JS. Los estilos viven en
`src/web/styles/studio-task.css` y el componente en
`src/web/components/StudioTaskPanel.tsx`; las métricas y colores siguen
el prototipo del kit externo R9 y Rust conserva la autoridad de datos,
estados y revisiones.

Con la serie `0001..0037`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | --- | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 550 270 | `88c2f395509b37c017e24737a1b8d7cb4d28b09db56bc8b89df93e6a49e12bdb` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 451 954 | `a56bce6cb19e20cbbe0ae25666632b2f07e50762e4ea26e24b8eb9245c858fee` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 174 015 bytes sobre la referencia fijada (7 550 270 frente a
7 376 255)  correspondientes a la serie completa `0001..0037`; el CSS
crece 5 088 bytes sobre la serie de HDB-311 (444 389 frente a 439 301)
por `studio-task.css`.

## Cabecera y búsqueda Studio (HDB-310 / R9-03)

Los parches `0038` y `0039` entregan la cabecera transversal y el panel
de búsqueda sin duplicar el motor: con la navegación Studio activa, toda
página del marco muestra sobre el contenido la barra superior del
prototipo (píldora «Modo local», miga de ámbito con el proyecto o «Todos
los proyectos», botón «Buscar · Ctrl K», separador, deshacer/rehacer,
tema y ajustes). En móvil la barra lleva el botón «Menú» que abre el
drawer y sustituye a la cabecera externa anterior. Deshacer y rehacer se
renderizan deshabilitados: Rust no tiene una pila global de deshacer,
así que no hay revisión válida que deshacer ni efecto que confirmar, y
nunca se simula uno. Ctrl+K y el botón abren el panel lateral derecho
del prototipo (540 px, fondo `#111b3757` en el reconocedor, cabecera con
«Cerrar», campo y regla) reutilizando la búsqueda clásica por proyecto:
con el campo vacío ofrece los destinos visibles del marco como
sugerencias en el orden de secciones del prototipo, y al escribir agrupa
los resultados reales por proyecto y tipo sin mostrar la respuesta del
texto anterior mientras la nueva busca. Escape cierra el panel y
devuelve el foco al botón que lo abrió, sin perder los enlaces
profundos (cada resultado sigue siendo el enlace a su tarea, documento
o decisión). La hoja de ficha cubre también la barra (capa fija a todo
viewport en modo Studio) y el tablero conserva su altura inicial con
los paddings del prototipo (`studio-board.css`). Sin la preferencia
Studio, la cabecera clásica y el diálogo centrado quedan intactos. Los
estilos viven en `src/web/styles/studio-topbar.css` y
`src/web/styles/studio-search.css`; el componente, en
`src/web/components/StudioTopBar.tsx`; las métricas y colores siguen el
prototipo del kit externo R9 y Rust conserva la autoridad de datos y
permisos.

Con la serie `0001..0041`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | --- | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 550 270 | `88c2f395509b37c017e24737a1b8d7cb4d28b09db56bc8b89df93e6a49e12bdb` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 451 954 | `a56bce6cb19e20cbbe0ae25666632b2f07e50762e4ea26e24b8eb9245c858fee` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 174 015 bytes sobre la referencia fijada (7 550 270 frente a
7 376 255), correspondientes a la serie completa `0001..0041`; el CSS
crece 4 211 bytes sobre la serie de HDB-314 (448 600 frente a 444 389)
por `studio-topbar.css` y `studio-search.css`. Los parches `0040` y
`0041` (correcciones del dictamen goldfish, sin renumerar la serie) no
cambian el CSS: `0040` devuelve el foco al `main` de la página al
cerrar la hoja sin opener usable (aperturas por enlace profundo o
resultado de otro proyecto, donde el opener registrado es `body`), y
`0041` incluye el motivo «sin revisión global disponible» en el nombre
accesible de deshacer y rehacer, no solo en el `title`.

## Filtros, vistas por actor y lote visible Studio (HDB-312 / R9-05)

El parche `0042` (corregido por `0043` y `0044`) entrega los tres cajones de organización del
prototipo sin duplicar motores: con la navegación Studio activa, el
botón «Filtros» abre el cajón lateral «Organizar tareas» (540 px,
fondo `#111b3757`, cabecera con «Cerrar») cuyo borrador —texto,
responsable, hito, agrupación del tablero y orden— llega a la URL
solo al pulsar «Aplicar», reutilizando los filtros de página y el
modo de carriles existentes; «Limpiar» restablece esos campos y la
selección, y «Alternar densidad» conmuta la densidad de tareas ya
persistida. La agrupación ofrece los modos de carril reales (sin
grupos y por hito); «Proyecto» y «Responsable» quedan como opciones
deshabilitadas nombradas, y el orden por prioridad o vencimiento,
sin motor en Rust, queda deshabilitado sobre el orden manual del
servidor. El botón «Vistas» abre «Mis vistas»: guardar la consulta
actual del actor local compartido sobre `/api/work/saved-queries`
(HDB-62, el mismo almacén que «Mi trabajo»), listar solo las vistas
del actor vigente, reabrir una ejecutándola en el servidor y
aplicando su filtro conservado a la URL, y eliminar tras
confirmación en el propio cajón. Las dimensiones sin campo en
`WorkFilter` (varias etiquetas, tipo, proyecto, prioridad, estados
excluidos, listas para empezar, preguntas y «sin hito») se anuncian
en el cajón cuando están activas en vez de perderse en silencio. El
botón «Acciones · N» de la fila resumen abre «Edición por lotes»,
que lista la selección visible con el recuento de ocultas excluidas,
pide estado y/o responsable (o archivar) y confirma con los
identificadores y el cambio antes de aplicar; la ejecución usa los
mismos endpoints que el tablero clásico (`tasks/move` para el
estado con sus fallos por tarea, `PUT` con `expectedRevision` para
el responsable y el archivo por tarea), conserva la selección y el
motivo del servidor ante un rechazo parcial y ofrece reintentar
solo las fallidas con revisiones releídas. En Studio la selección
sobrevive a ocultar tareas por el filtro (la poda clásica del
tablero no aplica) y ningún arrastre ni lote muta las ocultas. Sin
la preferencia Studio, el panel de filtros en línea y las barras
clásicas quedan intactos. Los estilos viven en
`src/web/styles/studio-organize.css`; los componentes, en
`StudioFilterDrawer.tsx`, `StudioViewsDrawer.tsx` y
`StudioBatchDrawer.tsx`; Rust conserva la autoridad de datos,
estados configurados y revisiones.

Con la serie `0001..0044`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | --- | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 550 270 | `88c2f395509b37c017e24737a1b8d7cb4d28b09db56bc8b89df93e6a49e12bdb` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 451 954 | `a56bce6cb19e20cbbe0ae25666632b2f07e50762e4ea26e24b8eb9245c858fee` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 174 015 bytes sobre la referencia fijada (7 550 270 frente a
7 376 255), correspondientes a la serie completa `0001..0044`; el CSS
crece 1 443 bytes sobre la serie de HDB-310 (450 043 frente a 448 600)
por `studio-organize.css`. El parche `0043` corrige los paddings
moviles del cajon (cabecera 12 px y cuerpo 14 px bajo 760 px, como el
prototipo) y deja el foco en el dialogo sin autofocus en campos.

## Cartera, tablero conjunto y alta Studio (HDB-313 / R9-06)

El parche `0045` entrega la cartera del workspace con la navegación
Studio activa: tarjetas por proyecto con prefijo, nombre, repositorio
y rama, conteo de hechas con barra de progreso y distintivos Git y
Boards derivados de la rama y de las tareas abiertas reales; el
botón «Añadir proyecto» abre el cajón lateral del prototipo (540 px)
cuyo guardado registra la raíz autorizada en el servidor Rust
(`POST /api/workspace/projects`: solo rutas dentro de la raíz del
workspace, duplicadas rechazadas sin escribir, manifiesto reescrito
de forma atomica); «Tablero conjunto» abre el tablero multiproyecto
con las tareas de todos los proyectos servidos, su clave completa
visible en cada tarjeta (por ejemplo HOD-101) y la apertura de la
tarea en su proyecto. Los componentes viven en
`StudioPortfolio.tsx` y los estilos en `studio-portfolio.css`; sin la
preferencia Studio, el overview clasico queda intacto. Rust conserva
la autoridad de datos, ámbito y persistencia.

Con la serie `0001..0045`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | ---: | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 550 270 | `88c2f395509b37c017e24737a1b8d7cb4d28b09db56bc8b89df93e6a49e12bdb` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 451 954 | `a56bce6cb19e20cbbe0ae25666632b2f07e50762e4ea26e24b8eb9245c858fee` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 174 015 bytes sobre la referencia fijada (7 550 270 frente
a 7 376 255), correspondientes a la serie completa `0001..0045`; el
CSS crece 1 911 bytes sobre la serie de HDB-312 (451 954 frente a
450 043) por `studio-portfolio.css`.

## Ajustes Studio con copia, diagnóstico y avisos (HDB-315 / R9-25)

El parche `0046` entrega la página de Ajustes Studio por grupos
(proyecto, preferencias, copia y recuperación y Acerca de y avisos
legales) con la navegación Studio activa: el grupo de proyecto abre
la configuración clásica y el alta de proyecto de HDB-313; el de
preferencias usa los mismos almacenes del cliente ya entregados (tema
`backlog-theme` de la píldora de la cabecera de HDB-310 y densidad
`hodei.taskDensity` del tablero, sin segundo almacén); el de copia
exporta solo el alcance de preferencias de este navegador (tema,
densidad y actor local, esquema `hodei-boards/preferences` versión 1),
diagnostica claves repetidas y títulos homónimos entre proyectos
servidos sin escribir nada, y recupera una copia tras validación
estricta y confirmación explícita, sin tocar los proyectos ni
sustituir la copia de seguridad del servidor. La sección Acerca de
conserva los avisos de HDB-277 con los mismos textos y `data-testid`
entregados (la línea de `boolbase` sigue declarando ISC sin texto de
licencia en el paquete fijado; no se inventa ninguno). Los componentes
viven en `StudioSettings.tsx` y los estilos en
`studio-settings.css`; sin la preferencia Studio, la página clásica
queda intacta. Rust conserva la autoridad de datos, ámbito y
persistencia del servidor.

Con la serie `0001..0046`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | ---: | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 564 479 | `bb608f95f468591d5cdf9fce921c9a6c0a17dc153e0b2df1c37d3ae4f551bb0d` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 454 641 | `616f40a90f3bb2f9e395a7722e39ba5d95722628721c2b28e613173ecbff121f` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 188 224 bytes sobre la referencia fijada (7 564 479 frente
a 7 376 255), correspondientes a la serie completa `0001..0047`; el
CSS crece 2 687 bytes sobre la serie de HDB-313 (454 641 frente a
451 954) por `studio-settings.css` (parches `0046` y `0047`).

Corrección `0047` (dictamen goldfish de HDB-315): el párrafo de
alcance del grupo de copia se alarga con texto verdadero («los
proyectos», «servidor local») para ocupar dos líneas a 1280×720
como el prototipo sin cambiar a 1440×900 ni a 390×844; los botones
«Diagnóstico local» y «Recuperar copia local» igualan las etiquetas
del prototipo que ya describían el flujo real; el icono de densidad
pasa a ser el `rows-3` del prototipo y el rojo de «Restablecer
preferencias» se declara con especificidad sobre la regla base de
botones para aplicar también en tema claro.

## Candado de reserva en la tarjeta Studio (HDB-336 / R9-04)

El parche `0048` cablea el claim de tarea en la tarjeta compartida
de HDB-311 (tablero y lista, misma tarjeta `TaskCard` en variante
Studio): pinta el glifo `lock-keyhole` de Lucide del prototipo
(`<circle cx="12" cy="16" r="1" />`, rect y arco del mismo trazado)
en la fila de metadatos `.studio-board-tend`, tras el icono de
documentación y antes del responsable, solo cuando la lista trae
una reserva vigente (`claimState` `held-by-you` o `held-by-other`
con generación; libre, expirada, liberada, en cuarentena o
desconocida no pintan candado). El glifo es un `svg` desnudo con el
tamaño compartido de 17 px de la fila, así que no cambia la altura
de la tarjeta; su nombre accesible declara titular y generación
cuando la lista los trae. El tipo `Task` declara los cuatro campos
aditivos del payload (`claimState`, `claimHolderSubject`,
`claimGeneration`, `leaseExpiresAtUnix`, con `null` declarado sin
reserva) que el servidor Rust ya exponía por tarea vía
`GET /api/tasks/{id}/eligibility`. Sin la navegación Studio, la
tarjeta clásica queda intacta y sin paquetes nuevos (137 paquetes,
igual que en HDB-315).

Con la serie `0001..0048`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | ---: | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 565 117 | `6411cef4a5884bf5dcbc3a9c027a0db3d3221f9d336939244d6ca9711deaa441` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 454 641 | `616f40a90f3bb2f9e395a7722e39ba5d95722628721c2b28e613173ecbff121f` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 638 bytes sobre la serie de HDB-315 (7 565 117 frente a
7 564 479) por el parche `0048`; el CSS no cambia.

## Sincronización Studio: entrega, Git y sesiones (HDB-316 / R9-23)

El parche `0049` (corregido por `0050`, `0051` y `0052`) entrega la superficie de sincronización del marco
Studio (antes vista declarada R9-23) con el estado local, Git y
Boards en carriles separados. El carril Git lee el checkout servido
(`GET /api/sync/lanes`: rama, revisión HEAD, suciedad acotada a la
raíz y divergencia con el upstream configurado; nunca afirma una
publicación). El carril Boards se deriva del borrador local de este
navegador (un título de tarea editado sin conexión, persistido por
raíz de proyecto en `hodei.sync.v1.<ruta>`) y de la relectura del
servidor local al confirmar: aplicado en local nunca se presenta como
confirmado por recibo remoto, en línea con el vocabulario de
`sync_presentation` (HDB-108). La revisión de entrega es un panel
lateral («Confirmar en Boards» reconcilia el borrador contra la
revisión con la que se basó —si el servidor cambió, hay conflicto,
nada se sobrescribe ni se fuerza ningún push y el borrador se
conserva— o pone la entrega en cola sin conexión; «Comprobar push
Git» solo lee la divergencia y no publica). La preparación de sesión
abre otro panel lateral que crea el worktree real de la tarea con el
mismo arranque HDB-86 que usa la CLI (`POST
/api/sync/worktree/start`, con sesión declarada persistida en este
navegador e inspección al reabrir) y vuelve a la rama del checkout
con la limpieza confirmada sin `--force` (`POST
/api/sync/worktree/cleanup`; lo sucio o ajeno se conserva y se
declara). La pestaña «Ejecución» de HDB-314 (R9-08) no se toca: esta
superficie no ejecuta código de tarea. Sin paquetes nuevos (137
paquetes, igual que en HDB-315).

Con la serie `0001..0052`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | ---: | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 582 194 | `d7c0b1d4d1a578152d11a71c2c0bfb6d6ac8230556a6511a6b01a9bed3d5615f` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 456 979 | `a0b29acb970f2ace3860519518807f3b0f3bc82e0215b4a80bb2341830f6647b` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

Con HDB-316 se añaden `studio-sync`, `sync-review-open`,
`sync-offline-toggle`, `sync-worktree-open`, `sync-conflict-check`,
`sync-note`, `sync-lanes-error`, `sync-git-lane`, `sync-git-value`,
`sync-boards-lane`, `sync-boards-value`, `sync-error`, `sync-notice`,
`sync-activity`, `sync-activity-empty`, `sync-activity-item`,
`sync-draft-section`, `sync-draft-task`, `sync-draft-title`,
`sync-draft-save`, `sync-draft-discard`, `sync-draft-status`,
`sync-delivery-panel`, `sync-delivery-env`, `sync-delivery-lanes`,
`sync-delivery-draft`, `sync-delivery-conflict`, `sync-conflict-discard`,
`sync-delivery-error`, `sync-delivery-notice`, `sync-delivery-confirm`,
`sync-delivery-push`, `sync-session-panel`, `sync-session-note`,
`sync-session-status`, `sync-session-task`, `sync-session-error`,
`sync-session-notice`, `sync-session-prepare` y `sync-session-main`.

## Pestaña Ejecución de la ficha Studio (HDB-317 / R9-08)

Los parches `0053` (corregido por `0054` y `0055`) entregan la pestaña
«Ejecución» de la hoja de tarea de HDB-314, hasta entonces slot
reservado: definición de terminado editable (marcar, editar texto,
añadir y quitar elementos, con su contador), plan de implementación,
notas de ejecución, resumen final y archivos modificados (una ruta por
línea), sin abandonar el panel. La pestaña no introduce un segundo
sistema de guardado: dibuja y edita el mismo estado de formulario de
`TaskDetails` y guarda por el mismo camino con revisión comprobada
(conflicto `TASK_CHANGED` sin sobrescribir, Escape que conserva la
edición en la pestaña y descarte explícito), de modo que alternar
entre Detalle, Relaciones y Ejecución nunca pierde el borrador. El
guardado de la ficha incluye ahora `modifiedFiles` en el mismo payload
(la API local ya lo aceptaba; la presentación clásica lo sigue editando
con sus chips inline sobre el mismo estado). Una fila de definición de
terminado vacía bloquea el guardado con el mismo criterio que un
criterio de aceptación vacío en Detalle: el error nombra el campo, la
pestaña Ejecución se activa y el foco vuelve a la fila vacía, sin
escribir nada. Sin paquetes nuevos (137 paquetes, igual que en
HDB-316). Nuevos `data-testid`: `studio-dod-count`, `studio-dod-check-*`,
`studio-dod-input-*`, `studio-dod-remove-*`, `studio-dod-add`,
`studio-task-plan`, `studio-task-notes`, `studio-task-summary` y
`studio-task-modified-files`.

Con la serie `0001..0055`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | ---: | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 585 468 | `bac67b8a02f24098a819683a660a4973c069c02ca2b5c8c990694bf6ad619a66` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 456 979 | `a0b29acb970f2ace3860519518807f3b0f3bc82e0215b4a80bb2341830f6647b` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 2 274 bytes sobre la serie de HDB-316 (7 585 468 frente a
7 582 194) por los parches `0053` a `0055`; el CSS no cambia.

## Flujo de dependencias y Relaciones entre proyectos (HDB-318 / R9-09)

Los parches `0056` a `0065` entregan la vista Flujo (ruta de
dependencias con nodos, conectores y estado de espera) y completan
la pestaña Relaciones de la ficha como editor de vínculos: tarea
principal mostrada, subtareas, «Depende de · todos los proyectos»,
documentos y decisiones enlazados y referencias por línea. Flujo
dibuja y recorre el corpus real de tareas de todos los proyectos
del workspace (cada endpoint de proyecto, sin motor de grafo
propio) y Relaciones guarda por el mismo camino de `TaskDetails`
con revisión comprobada; la validación de existencia, ambigüedad,
autodependencia y ciclos —incluidas las dependencias cruzadas de
proyecto— es del servidor Rust. Sin paquetes nuevos (137 paquetes,
igual que en HDB-317). Nuevos `data-testid`: `studio-layout-flow`,
`studio-flow`, `studio-flow-node-center`, `studio-flow-node-*`,
`studio-flow-linked-*`, `studio-flow-independent-*`,
`studio-flow-reason`, `studio-flow-link-open`,
`studio-flow-link-dialog`, `studio-flow-link-task`,
`studio-flow-link-check-*`, `studio-flow-link-save`,
`studio-flow-link-error`, `studio-flow-agent`, `studio-task-parent`,
`studio-relation-dep-*`, `studio-relation-doc-*` y
`studio-task-references`. El parche `0065` (corrección tras la
revisión independiente) restaura la sangría del UA del prototipo en
la leyenda de los fieldsets de Relaciones (`padding-inline: 2px`,
que el preflight del bundle ponía a 0, y su interlineado heredado
1.48 en vez de 19 px) y alinea las métricas de los titulares de
Flujo con el `h3` del prototipo (16 px, interlineado 1.48 heredado,
en vez de 1.17em/24 px).

Con la serie `0001..0065`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | ---: | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 600 524 | `79ca3f88275c96c960454125187ca57da8b8be13e5a5ea4f5e6af25ddfd9c832` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 460 536 | `4b8cc3e06d548a60f0fdafb3a1abb53822a1486bf04af609fc5987773dd8b5d5` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 15 056 bytes y el CSS 3 557 sobre la serie de HDB-317
por los parches `0056` a `0065`.

## Conversación de la ficha y cola Preguntas (HDB-319 / R9-10)

Los parches `0066` a `0071` completan la pestaña Conversación de la
ficha Studio —preguntas y decisiones con su cola de pendientes,
panel de respuesta con promoción a decisión, nueva pregunta y
comentarios como mensajes— y entregan la cola Preguntas de Studio
(tarjetas por tarea con preguntas abiertas y acción Responder de
vuelta a la ficha en Conversación). Todo guarda por los contratos
Rust ya existentes: preguntar, responder y comentar son escrituras
de tarea con revisión comprobada (`expectedRevision`, 409 ante un
cambio concurrente) y la promoción reutiliza `promote-answer`
idempotente, que enlaza la decisión creada sin duplicarla al
reintentar; no se crea ningún sistema paralelo de decisiones. El
contador de la pestaña (el punto tras «Conversación») y el del rail
se retiran al resolver la última pregunta pendiente: la casilla del
rail de Studio deja de pintarse a cero, como en el `nav()` del
prototipo. Los parches `0068` a `0070` son correcciones medidas
sobre el cotejo: la casilla de promoción en flujo con su margen
completo de 3 px (la etiqueta quedaba 3 px corta y desplazaba el
resto de la hoja) y el salto de línea del botón Responder en móvil.
El parche `0071` corrige el guardado secuencial por pieza: si la
respuesta se guardaba y la promoción fallaba, el borrador ya se
había limpiado y el reintento quedaba bloqueado; ahora el borrador
de respuesta se conserva hasta que la promoción aterriza, el cuerpo
guardado se recuerda en la sesión del panel para no reenviar la
respuesta (el servidor la rechazaría con 400 antes de promover) y
la tarea se refresca tras las piezas ya guardadas.
Sin paquetes nuevos (137 paquetes, igual que en HDB-318). Nuevos
`data-testid`: `studio-question-*`, `studio-answer-*`,
`studio-promote-*`, `studio-new-question`, `studio-new-comment`,
`studio-feedback-card-*` y `studio-feedback-responder-*`. La vista
clásica conserva su sección de preguntas intacta; en modo creación
los campos de Conversación quedan deshabilitados hasta que la tarea
existe.

Con la serie `0001..0071`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | ---: | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 606 405 | `e324f95356ba3f08d057e5f8bc4ff092b40f9e4b34a58e8e9aa6f7a5865fb3e9` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 461 385 | `197ccd8ed33fd6e21f4b1935c381ab65901f37fea316df36a0eda8e55159d2a9` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 5 881 bytes y el CSS 849 sobre la serie de HDB-318
por los parches `0066` a `0071`.

## Expediente de la ficha (HDB-320 / R9-11)

Los parches `0072` a `0074` completan la pestaña Expediente de la
ficha Studio, que hasta HDB-319 era el slot reservado nombrado:
versión guardada con su exportación JSON, caja de resumen (título,
estado y responsable guardados, impedimento, reserva y acceso a la
gestión), pendientes por verificar, preguntas abiertas, evidencias
por revisión, documentos y decisiones y ejecuciones; bajo «Gestionar
reserva y evidencias» se despliega la gestión completa —evidencias
por criterio con su estado derivado y su aceptación, formulario para
vincular una evidencia declarada a un criterio y a un archivo
autorizado (solo localizadores clasificados por Rust como permitidos
y existentes: referencias del proyecto o adjuntos en custodia),
archivos y referencias con apertura por las rutas confinadas
existentes, actividad cronológica y recuperación del archivo ausente
(«Volver a comprobar» o revinculación) sin mostrar rutas absolutas
del servidor—. Todo reutiliza los contratos Rust de evidencia ya
existentes (`GET`/`POST /api/tasks/{id}/evidence`,
`POST /api/tasks/{id}/evidence/accept` y la exportación portable,
para la que HDB-320 añade
`GET /api/tasks/{id}/evidence/export`: misma carga visible y mismo
confinamiento hosted que la lectura (`claim_route_load`,
`hosted_dir_confined`/`file_confined_to_root`, auditoría y 404
uniforme); la rama hosted construye el documento con `store.load`
+ `build_export`, lo mismo que `task_evidence::export` de la CLI);
no se crea un segundo sistema de
evidencias. La lectura de la pestaña exige frescura
(`requireFreshness=true`): una aceptación de una revisión anterior
de la tarea se presenta como obsoleta y no cuenta como aceptada.
El parche `0073` deriva el impedimento de la caja desde las
dependencias guardadas contra el corpus del workspace ya cargado
para Relaciones (la puerta de readiness de Detalle, entregada en
HDB-314, sigue sin mostrar dependencias de otro proyecto) y el
`0074` fija la precedencia de esa espera sobre el texto heredado de
readiness. Sin paquetes nuevos. Nuevos `data-testid`:
`studio-expediente-version`, `studio-expediente-export`,
`studio-expediente-box`, `studio-expediente-reserva`,
`studio-expediente-manage`, `studio-expediente-pending-title`,
`studio-expediente-pending-*`, `studio-expediente-questions-title`,
`studio-expediente-evidence-title`, `studio-expediente-evidence-*`,
`studio-expediente-docs-title`, `studio-expediente-doc-*`,
`studio-expediente-executions-title`, `studio-expediente-exec-*`,
`studio-expediente-manage-area`, `studio-expediente-loading`,
`studio-expediente-error`, `studio-expediente-retry`,
`studio-expediente-notice`, `studio-expediente-support-*`,
`studio-expediente-missing-*`, `studio-expediente-recheck-*`,
`studio-expediente-acceptance-*`, `studio-expediente-accept-*`,
`studio-expediente-criterion`, `studio-expediente-method`,
`studio-expediente-result`, `studio-expediente-knowledge`,
`studio-expediente-note`, `studio-expediente-artifact`,
`studio-expediente-add`, `studio-expediente-ref-*`,
`studio-expediente-ref-open-*`, `studio-expediente-att-*`,
`studio-expediente-att-open-*` y `studio-expediente-activity-*`.
Los parches `0072`–`0074` no eliminan ninguna línea de
Coordination en el diff; en modo creación la pestaña muestra la
guarda «Guarda la tarea para generar su expediente.».

Con la serie `0001..0074`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | ---: | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 624 208 | `f0ed7e75fe4003ac7474b75ffbda7b07dffac3a8cd2c786d5bdfecb06deb88eb` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 461 539 | `0c340ad03ed42f3da1fab8df8c40807861ea4c052dbe9e809f2dc9d465b15dbc` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 17 803 bytes y el CSS 154 sobre la serie de HDB-319
por los parches `0072` a `0074`.

## Biblioteca transversal e importación Markdown Studio (HDB-321 / R9-12)

Los parches `0075` a `0079` entregan la página Biblioteca Studio
(ruta `library` bajo el marco, que sustituye a la vista declarada
R9-12: `declaredTask` pasa a `null` en `studio-frame.ts`), que lee
todos los proyectos del workspace a través de los contratos Rust
existentes de metadatos —`GET /api/work/library` (documentos,
decisiones y referencias/adjuntos de las tareas) y
`GET /api/tasks?crossBranch=true` por proyecto—, agrupa por
tarjeta de proyecto y tipo (Documentos y Decisiones, con el alta
«Nuevo» enlazada al editor real del proyecto propietario), busca
por título y carpeta/estado en la URL (`?q=`, para volver sin
perder el contexto) y enlaza cada registro a su página real en el
proyecto dueño; la sección «Archivos y referencias de las tareas»
abre la tarea propietaria y ofrece los adjuntos en custodia por
sus rutas confinadas existentes. La importación Markdown escribe
a través del contrato nuevo y mínimo
`POST /api/work/library/import` (mismo almacén y serialización de
documentos, sin almacén paralelo): valida antes de escribir
(título, contenido no vacío de hasta 256 KiB y tipo del
vocabulario de documentos) y, ante un título gestionado repetido,
exige un destino explícito —crear (`destination=create`) o
reemplazar el existente (`destination=replace` con `replaceId`,
con la revisión del fichero como cerca del reemplazo)—; sin
destino responde 409 con la identidad del documento existente y
no escribe nada. La vista previa del diálogo es el contenido
exacto que se envía; cancelar tras la vista previa y cualquier
rechazo (extensión, tamaño o UTF-8 en el cliente; 400/409 del
contrato) dejan el árbol intacto, como prueba el arnés
`compat/runner/hdb321_receipt.py`. El parche `0076` alinea la
página con el prototipo (peso real del resumen, interlineado del
buscador, color y márgenes del panel, tamaño móvil) y el `0077`
pasa los enlaces a anclas completas (el router anidado duplicaba
el prefijo del proyecto) y fija la rejilla móvil del resumen; el
`0079` pasa el enlace de tarea de «Archivos y referencias» a un
ancla plana con el `href` de un solo prefijo que calcula
`taskLinkTarget`, porque `TaskLink` lo enrutaba por `useHref` y el
basename por proyecto lo duplicaba (`/projects/hod/projects/hod/
board/…`) aunque el clic abriera el panel correcto.
Excepciones declaradas de la superficie: el campo de búsqueda no
existe en la página del prototipo (lo exige el AC1; comparte fila
con el resumen y el botón Importar sin alterar la altura de la
fila) y la línea meta omite el segmento «· rN» del prototipo
porque el contrato Rust no almacena un contador de revisiones
(el coste queda en los slices de la evidencia). Sin paquetes
nuevos. Nuevos `data-testid`: `studio-library`,
`studio-library-summary`, `studio-library-search`,
`studio-library-import-open`, `studio-library-cards`,
`studio-library-card`, `studio-library-doc-new`,
`studio-library-decision-new`, `studio-library-doc`,
`studio-library-decision`, `studio-library-refs-title`,
`studio-library-refbox`, `studio-library-ref-task`,
`studio-library-attachment`, `studio-library-ref-code`,
`studio-library-import-dialog`, `studio-library-import-project`,
`studio-library-import-file`, `studio-library-import-title`,
`studio-library-import-preview`, `studio-library-import-duplicate`,
`studio-library-import-destination-create`,
`studio-library-import-destination-replace`,
`studio-library-import-cancel`, `studio-library-import-confirm`,
`studio-library-import-error`,
`studio-library-import-server-error`, `studio-library-imported`,
`studio-library-error` y `studio-library-retry`.

Con la serie `0001..0079`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | ---: | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 638 904 | `95fd386847aed66b4eba50d999bcf73cdbabbc3830c6fa7408d04411fc9cfdbe` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 464 497 | `fb84e595ae54ab71f0269a77894ab0170e14a58f1d800d39acbdcb463dbe7a1c` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 14 696 bytes y el CSS 2 958 sobre la serie de HDB-320
por los parches `0075` a `0079` (el `0078` fija el espaciado de
letra del título de referencias en el valor medido del prototipo,
-0,475 px, y el `0079` corrige el `href` de la tarea de referencias).

## Documentación del proyecto Studio (HDB-322 / R9-13)

El parche `0080` sustituye las rutas `documentation` y
`documentation/:id/:title?` por la página Documentos Studio
(`StudioDocumentation`): índice por carpetas con búsqueda en la
URL y filtro «Solo archivo», lector con la revisión servida
(`rev <7 hex>`, SHA-256 del fichero), descarga Markdown, archivar/
restaurar y la lista «Relaciones» de tareas que enlazan el
registro (ida y vuelta con la ficha), y un panel editor lateral
con título, carpeta opcional, herramientas Markdown (Encabezado,
Negrita, Lista, Código), vista dividida/texto/vista previa y el
selector «Vincular tareas y documentos» (enlaza y desenlaza
reescribiendo la lista `documentation` completa de la tarea —la
ruta HTTP de tareas reemplaza la lista entera e ignora los campos
aditivos `addDocumentation`/`removeDocumentation`, que
responderían 200 sin enlazar— cercada por la revisión fresca de
la tarea releída al pulsar). Lee y escribe solo por los contratos
existentes (`/api/docs`, `/api/tasks`): sin almacén ni formato
paralelo. El guardado envía la cerca `expectedRevision` (SHA-256
servida en lectura como `revision` por el contrato Rust de
HDB-322): ante un 409 el servidor no escribe nada y el panel
conserva los dos textos con resolución explícita (guardar el
propio sobre el servidor o descartarlo y cargar el del servidor);
el aviso de guardado solo aparece tras releer el documento y
contrastar el contenido enviado. Desde el parche `0092`
(corrección goldfish de HDB-322) el panel es fail-closed ante una
revisión ausente: si la lectura servida no trae revisión, se
niega a guardar y a enlazar con error visible, nunca convierte
la ausencia en una escritura sin cerca; y tras el 200 del enlace
relee la tarea y contrasta que su lista `documentation` refleja
el enlace enviado antes de mantenerlo, con el estado ocupado
(`busy`) durante el toggle para que un doble clic no deshaga
visualmente el enlace ganador. Sin paquetes nuevos. Nuevos `data-testid`:
`studio-documentation`, `studio-docs-search`,
`studio-docs-only-archived`, `studio-docs-new`, `studio-docs-count`,
`studio-docs-index`, `studio-docs-doc`, `studio-docs-reader`,
`studio-docs-reader-code`, `studio-docs-revision`,
`studio-docs-markdown`, `studio-docs-edit`, `studio-docs-archive`,
`studio-docs-reader-title`, `studio-docs-prose`,
`studio-docs-relations`, `studio-docs-relations-title`,
`studio-docs-relation`, `studio-docs-editor`, `studio-docs-close`,
`studio-docs-editor-title`, `studio-docs-editor-type`,
`studio-docs-editor-folder`, `studio-docs-format-heading`,
`studio-docs-format-bold`, `studio-docs-format-list`,
`studio-docs-format-code`, `studio-docs-editor-mode`,
`studio-docs-editor-text`, `studio-docs-editor-preview`,
`studio-docs-linkdetails`, `studio-docs-link-task`,
`studio-docs-cancel`, `studio-docs-save`, `studio-docs-conflict`,
`studio-docs-conflict-mine`, `studio-docs-conflict-server`,
`studio-docs-conflict-overwrite`, `studio-docs-conflict-discard` y
`studio-docs-notice`.

La página Planificación Studio (HDB-323, R9-15; parches `0093` a
`0099`) sustituye la ruta `milestones` del proyecto cuando el marco
Studio está activo (con el marco desactivado renderiza intacta la
página clásica `MilestonesPage` por las mismas props) y muestra los
hitos con su progreso (hechas/total y barra), su fecha de entrega y
sus tareas en orden de ordinal —la misma ordenación que las
columnas del tablero—, con la iteración por tarea y el avatar del
responsable, más la caja «Sin hito». La cabecera de iteración y
equipo deriva el valor dominante entre las etiquetas de
planificación por tarea (en la semilla prístina, sin extensión,
«Sin iteración · Sin equipo»): el prototipo pinta campos de
proyecto sin contrapartida en el modelo Rust. «Nuevo hito» y
«Editar» abren el diálogo Nombre/Entrega sobre los contratos
existentes (`POST`/`PUT /api/milestones`); «Archivar» confirma con
el texto honesto del contrato Rust (archivar no toca las tareas:
la referencia se conserva y el hito vuelve a mostrarlas si se
restaura) contra la promesa del prototipo, que limpiaba la
referencia. «Ver por hitos» navega al tablero, cuyos carriles se
conservan sin tocar. Cada título de tarea abre la ficha Studio
(`TaskLink`) como en Documentos. El botón «Asignar tareas» abre el
panel «Planificar un lote» (selector de hito, iteración destino y
casillas por tarea en orden de ordinal) sobre las rutas nuevas
`POST /api/work/team-plan/preview` y `/apply`, caras HTTP locales
del motor `planning_preview.rs` (las mismas que usa la CLI): la
previsualización no escribe nada y el panel muestra, antes de
confirmar, el reparto resultante por equipo (conteo de las
entradas aplicables por su equipo destino, servido por el motor) y
el detalle por tarea (iteración, equipo e hito desde→hacia, con el
hito conservado marcado cuando la selección lo omite). Omitir el
hito es la opción por defecto («Conservar hito actual»,
`MilestoneChange::Keep`), distinta de «Sin hito» (limpiar), porque
AC3 de R9-15 exige que omitir conserve el valor previo. El equipo
se elige en el propio paso de previsualización («Actualizar
equipo» reejecuta la previsión del motor y refresca el reparto),
sin desplazar ningún borde del formulario. Confirmar aplica con
las revisiones servidas en la previsión como cerca
(`expectedRevisions`): una tarea cambiada entre medias degrada a
entrada `conflict` sin escribirla, el panel avisa con el conteo
y sus identificadores («N tarea(s) en conflicto no se aplicó/
aplicaron — ids cambió/cambiaron desde la previsualización», y
además «el resto del lote sí se aplicó» cuando alguna tarea sí
entró, o «ninguna otra tarea del lote se aplicó» cuando ninguna
entró) y no anuncia éxito; una previsualización sin
conflictos se anuncia («Plan actualizado») solo tras releer el
estado. Nuevos `data-testid`: `studio-plan`,
`studio-plan-new-milestone`, `studio-plan-assign-open`,
`studio-plan-by-milestones`, `studio-plan-notice`,
`studio-plan-milestone-box`, `studio-plan-milestone-title`,
`studio-plan-milestone-count`, `studio-plan-milestone-due`,
`studio-plan-milestone-edit`, `studio-plan-milestone-archive`,
`studio-plan-progress`, `studio-plan-task`, `studio-plan-task-title`,
`studio-plan-task-iteration`, `studio-plan-assign-panel`,
`studio-plan-assign-close`, `studio-plan-ms-select`,
`studio-plan-iteration-input`, `studio-plan-task-check`,
`studio-plan-preview-btn`, `studio-plan-distribution`,
`studio-plan-team-input`, `studio-plan-team-apply`,
`studio-plan-preview-entry`, `studio-plan-conflict`,
`studio-plan-back-btn`, `studio-plan-confirm-btn`,
`studio-plan-milestone-panel`, `studio-plan-ms-close`,
`studio-plan-ms-name`, `studio-plan-ms-due`, `studio-plan-ms-save` y
`studio-plan-archive-confirm`.

La página Agentes Studio (HDB-324, R9-17; parche `0100`) sustituye
el destino declarado `agents` cuando el marco Studio está activo
(con el marco desactivado renderiza intacta la vista declarada) y
une el panel de coordinación con la reserva real de Rust: el héroe
«Siguiente tarea disponible» es la selección servida por la ruta
nueva `GET /api/work/next?actor=…` (el mismo motor
`preview_next` que la CLI `task next` sin `--claim`;
previsualizar nunca reserva), el selector elige la tarea sobre el
corpus del proyecto, «¿Por qué esta tarea?» muestra los motivos de
elegibilidad servidos por `GET /api/tasks/{id}/eligibility` (en
verde, «Sin impedimentos para este actor», cuando la lista servida
está vacía) y la línea de reserva declara titular, estado y
vencimiento del lease reales, con el tiempo restante calculado
desde el vencimiento servido. Reservar, Renovar y Liberar (30
minutos; liberación con diálogo propio de confirmación) van a los
endpoints de claims existentes con el actor local compartido como
contexto de coordinación: la selección de actor no concede
permisos —en el perfil hosted gated, un actor seleccionado sin
permiso de escritura sigue denegado en las escrituras y el panel
muestra el rechazo sin éxito falso—, y un claim competido responde
409, que el perdedor ve en el aviso de error mientras el titular
releído sigue siendo el ganador. La caja de evidencias lee
`GET /api/tasks/{id}/evidence`, añade soporte declarado sin
cambiar el estado de la tarea y acepta por criterio con la
revisión servida como cerca. La cápsula de contexto proyecta en la
forma del prototipo los campos servidos (tarea, elegibilidad y
evidencias); el botón JSON descarga la cápsula completa de Rust
desde `GET /api/tasks/{id}/context`. Las pestañas Catálogo (con el
conteo real servido por `GET /api/capabilities/discover`) y Consola
JSON quedan reservadas a R9-18 con aviso declarado, sin simular
esa pantalla. Al cambiar el actor compartido, el panel vacía la
selección, la elegibilidad, las evidencias y los avisos antes de
cargar el contexto del nuevo actor. «Detalle» y «Proponer cambio»
abren la ficha real de la tarea elegida (donde el botón de
propuesta sigue declarado hasta R9-20). Nuevos `data-testid`:
`studio-agents`, `studio-agents-tab-coordination`,
`studio-agents-tab-catalog`, `studio-agents-tab-console`,
`studio-agents-api`, `studio-agents-api-panel`,
`studio-agents-scope`, `studio-agents-notice`,
`studio-agents-notice-dismiss`, `studio-agents-error`,
`studio-agents-error-retry`, `studio-agents-error-dismiss`,
`studio-agents-loading`, `studio-agents-hero`,
`studio-agents-next-title`, `studio-agents-select-next`,
`studio-agents-task-select`, `studio-agents-detail`,
`studio-agents-propose`, `studio-agents-why`,
`studio-agents-priority`, `studio-agents-reasons`,
`studio-agents-reservation`, `studio-agents-actions`,
`studio-agents-claim`, `studio-agents-renew`,
`studio-agents-release`, `studio-agents-holder-only`,
`studio-agents-blocked-claim`, `studio-agents-evidence`,
`studio-agents-evidence-add`, `studio-agents-evidence-form`,
`studio-agents-evidence-criterion`,
`studio-agents-evidence-method`, `studio-agents-evidence-result`,
`studio-agents-evidence-note`, `studio-agents-evidence-save`,
`studio-agents-evidence-item`, `studio-agents-evidence-accept`,
`studio-agents-context`, `studio-agents-context-download`,
`studio-agents-context-pre` y `studio-agents-release-confirm`.

El modo «Mi trabajo» Studio (HDB-324, R9-17; parche `0101`) monta
la ruta `my-work` sobre el tablero Studio con el marco activo (con
el marco desactivado renderiza intacta la página clásica
`MyWorkPage`): título «Mi trabajo», sin badge de conteo ni botón
de alta, y el pool del actor compartido —tareas asignadas a él o
reservadas por él con el lease vigente— sobre el corpus de todos
los proyectos del workspace, desde los campos de claim servidos en
la lista de tareas más el informe `GET /api/work/my-work` en unión
(la vía que conserva las reservas en el perfil hosted, cuyas
listas no exponen al titular). Cambiar de actor vacía la
selección por lotes, cierra la ficha abierta del actor previo
(parche `0108`: el panel escucha el mismo evento y cierra por la
vía de guardar borrador y cerrar) y repone el pool del nuevo
actor; las
pestañas Tablero/Lista/Flujo cambian el layout dentro de la propia
ruta sin navegar al tablero del proyecto, y abrir una tarea de
otro proyecto navega a la ficha en su proyecto propietario, como
en Flujo. Nuevo `data-testid`: `studio-mine` en la raíz del
tablero en este modo.

Con la serie `0001..0108`, el manifiesto registra (Bun `1.3.13`):

| Recurso servido | Ruta en `web_assets.rs` | Bytes | SHA-256 | Igual al rebuild |
| --- | --- | ---: | ---: | --- |
| `index.html` | `/` | 4 351 | `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd` | Sí |
| `chunk-sv6qq5ky.js` | `/chunk-sv6qq5ky.js` | 7 698 332 | `66aa2cde56ccef5bd16e5556e714c6c843a5f142152a59d9e459571bdd0a03aa` | Sí |
| `chunk-t03whq8k.css` | `/chunk-t03whq8k.css` | 479 569 | `86336e953a18cda0465b5a1baeca868e091484e66f28744ee21872c0c5ea432a` | Sí |
| `favicon-nj6r3f8v.png` | `/favicon-nj6r3f8v.png` | 30 987 | `3fd9e867f854efd0ba9cbf0ba7a763af02c9fa901deffec8c152fcc0ec8daf70` | Sí |

El JS crece 22 390 bytes y el CSS 1 599 sobre la serie de HDB-323
por los parches `0100` a `0108` (la página Agentes con la
coordinación servida por Rust —héroe `task.next`, motivos, reserva
con tiempo restante, evidencias y cápsula—, el modo «Mi trabajo»
del tablero por actor con el corpus transversal y el vaciado del
contexto al cambiar de actor, el orden del corpus en ese modo —los
ordinales por proyecto no son comparables entre proyectos—, la
lectura de motivos bloqueantes servidos en el panel de Agentes y,
en la corrección goldfish de HDB-324, el alcance «bloqueantes» de
la línea sin impedimentos —el conjunto filtrado en cliente cuenta
`status-not-initial` como no bloqueante: no impide reservar, solo
ser la siguiente servida— y el cierre de la ficha abierta al
cambiar de actor).
Con la serie de HDB-323 el JS crecía 18 110 bytes y el CSS 3 538
por los parches `0093` a `0099` (la página Planificación y el panel
de asignación con la previsualización del motor, el equipo elegido
en la previsualización, las métricas finas medidas en el
prototipo local —cabecera, peso de la clave, casillas en flujo con
márgenes nativos y orden por ordinal— y el aviso de conflicto
preciso, que distingue las tareas en conflicto no aplicadas del
resto del lote sí aplicado).
Con la serie de HDB-322 el JS crecía 18 928 bytes y el CSS 9 935
por los parches `0080` a `0092` (el `0081` fija las métricas de
Documentos medidas en el prototipo local, el `0082` el padding
lateral y el prefijo del proyecto propietario, el `0083` las
métricas finas y la cerca fresca, el `0084` el enlace por lista
completa de tareas y las métricas del lector, el `0085` la prosa
medida del lector y el enlace optimista, el `0086` los
encabezados de prosa sobre el contenedor real del renderizador,
el `0087` las variables de la columna de lectura del oráculo, el
`0088` las reglas de prosa en la capa utilities, el `0089` la
sangría de lista, el anillo de foco y la revisión móvil, el
`0090` los paddings proporcionales del lector y el flujo móvil,
y el `0091` las fracciones de rejilla y la envoltura móvil; el
`0092` de la corrección goldfish suma 500 bytes de JS sin CSS
(revisión servida obligatoria fail-closed al guardar y al
enlazar, contraste del enlace releído tras el 200 y estado
ocupado durante el toggle)).

La página Decisiones Studio (HDB-326, R9-14; parches `0115` a
`0127`) sustituye el registro clásico de decisiones en el marco
Studio por el índice del prototipo sobre el contrato existente:
índice con el estado destacado, cuerpo por secciones servidas
(Contexto, Decisión, Consecuencias y Alternativas), tareas
enlazadas y procedencia (origen registrado, sustituciones directas
en ambos sentidos y razón vigente). Aceptar, rechazar, reabrir y
sustituir reutilizan `PUT /api/decisions/{id}` con estado,
`supersededBy` y `resolutionReason`: no hay contrato nuevo ni
tienda paralela; el motor Rust rechaza los ciclos de sustitución
(400 sin escribir) y la puerta hosted deniega la revisión sin
permiso (403 de la puerta de ruta `WriteDecision`, ejercitado por
el focal `escapes::ac2_readonly_decision_review_denied_hosted_hdb326`).
Los candidatos a sustituir son todas las decisiones activas
excepto la propia: el prototipo los limita a las aceptadas, pero
con esa regla un ciclo sería inalcanzable desde la interfaz y la
negativa del servidor no podría ejercitarse; el almacén admite
cualquier sustituta activa y rechaza archivadas, auto-sustituciones
y ciclos. La corrección goldfish de HDB-326 cerca además el PUT
de decisiones con la misma convención que documentos (HDB-322):
el servidor sirve `revision` (SHA-256 del fichero) en lecturas y
respuestas de escritura, el PUT de revisión/sustitución acepta
`expectedRevision` y ante desajuste responde 409 sin escribir
(revalidado en el almacén bajo lock); el panel envía siempre la
revisión servida capturada al abrir y se niega fail-closed si
falta, así que un cambio concurrente entre abrir y confirmar se
ve como 409 con el texto concurrente intacto y el del panel
conservado. El PUT sin revisión por API directa sigue legacy
escribiendo, como en documentos; esta página nunca lo usa. Las
opciones de sustitución muestran el estado de la candidata, el
aviso sin candidatas dice la regla real (basta otra decisión
activa distinta de la propia), el conteo de relaciones declara su
alcance («corpus visible») con nota explícita si la sucesora queda
fuera de él, y el panel restaura el auto-foco a la nota al abrir.
Con la serie de HDB-326 el JS crecía 20 645 bytes y el
CSS 1 860 (la página Decisiones con su panel de revisión y el
editor por secciones, las métricas del cuerpo y del panel medidas
en el prototipo local —márgenes de párrafo del contenedor flex,
ritmo de secciones y paddings del panel y del lector—
y la envoltura por botón de las acciones en móvil); el `0127` de
la corrección suma 683 bytes de JS sin CSS.

La página Agentes Studio (HDB-327, R9-18; parches `0128` a
`0132`) completa su pestaña Catálogo sobre el contrato de
capacidades existente (`capabilities.rs`): la lista declarada
sale del `GET /api/capabilities/discover` local sin filtrar, el
conjunto disponible de `discover` bajo el perfil elegido
(local completo o local de solo lectura) y la superficie
(todas, CLI, MCP o WebMCP), y el contrato de la operación
seleccionada de `GET /api/capabilities/describe` (resultado,
campos obligatorios y resto de campos, condicionales si los
hay, permiso, efecto, versión, idempotencia, conexión y
aliases por superficie). El conteo visible —en la pestaña, en
«N capacidades» y en el drawer— sale siempre de esos documentos
servidos, nunca de una constante: las operaciones denegadas o
ausentes en el contexto elegido se conservan visibles con el
distintivo «No disponible», y su detalle muestra el motivo y la
alternativa que responde el servidor (403
`permission-denied`, 404 `not-on-surface`, entre otros), sin
botón de acción que finja ejecutarlas; la ejecución desde la
consola JSON es R9-19 y esa pestaña queda declarada. El botón
API local abre un drawer lateral con los extremos reales y sus
límites (parámetros válidos y 400, versión no soportada con
lista vacía, veredictos 200/403/404 de `describe`, perfil local
siempre en este servidor y áreas sin catalogar), con el foco en
su botón de cierre al abrir y restaurado al botón API local al
cerrar. La corrección goldfish de HDB-327 le da además la trampa
de foco que su `aria-modal="true"` anuncia: Tab y Shift+Tab
ciclan dentro del drawer (Escape sigue cerrando y el foco vuelve
al botón API local), y el nombre accesible y el título de la
pestaña Catálogo declaran ambos conteos servidos («N declaradas
en total, M disponibles en este perfil») para que el total sin
filtrar de la pestaña no se lea como conteo del contexto. Con la
serie de HDB-327 el conteo de parches pasa a 132.

La página Revisiones Studio (HDB-328, R9-20; parche `0133`) es la
bandeja de propuestas de cambio sobre el contrato existente
(`/api/tasks/changes`): lista con estado derivado en vivo
(pendiente, conflicto, aplicada, retirada, reemplazada),
comparativa base/actual/propuesta por campo servida en
`fieldDiff`, y el recibo local vinculado tras aplicar, con
descarga y retorno a la ficha. Desde la ficha, el botón
«Proponer cambio» (reservado en HDB-314) abre el panel de
propuesta: se guarda para revisión sin modificar la tarea, y otro
actor la revisa tomando la propuesta en revisión (el servidor la
re-liga a ese actor con un token nuevo en el perfil local,
conservando al proponente original en la preview guardada),
aplicándola o retirándola bajo la cerca de revisión y la reserva
vigentes; un conflicto conserva el candidato y ningún éxito se
anuncia sin corroborar la respuesta contra el recibo persistido
que devuelve la relectura de la revisión (corrector de HDB-328,
parche `0138`: si el persistido difiere del anunciado, se descarta
el anunciado y se muestra el persistido o el error). Con la serie
de HDB-328 el conteo de parches pasa a 138 con los ajustes de
retícula, navegación y alineación medidos en la evidencia.

La página Ejecuciones Studio (HDB-329, R9-22; parche `0139`) es el
centro de ejecuciones servido por Rust sobre el outbox INT-01
existente (`/api/executions*`), sin tienda paralela ni cambio de
contrato: emisión determinista por tarea, revisión y criterio
(reemitir replaya la misma identidad), entrega al ejecutor de
referencia del proceso servidor con respuesta perdida simulable
y reconciliación por consulta antes de cualquier reemisión;
los reintentos deduplican recibos por secuencia y ningún éxito
se anuncia sin corroborar la proyección releída del registro.
Cada solicitud enlaza a la evidencia de su criterio en la
pestaña Expediente de la ficha (HDB-320). El resultado del
ejecutor de referencia es una simulación determinista y se
etiqueta como tal: nunca es una publicación de Fabric ni
acredita el criterio por sí solo. Sin proveedor Fabric
configurado en el servidor (endpoint y transporte wire), el
centro declara la indisponibilidad en lugar de fabricar una
publicación. Con la serie de HDB-329 el conteo de parches pasa
a 139, a 145 con los ajustes medidos en la evidencia R9-22
(padding del workspace, parche `0140`; ritmo del prototipo
a 12 px con h2 a 19 px, parche `0141`; hueco título-caja
de 20 px, parche `0142`; peso de selectores y margen del
registro, parche `0143`; iconos del prototipo, píldora
corta en móvil y padding de selectores, parche `0144`; y
selectores a 13px/550 del prototipo, parche `0145`) y a 146
con el corrector de HDB-329 (parche `0146`: línea honesta
que declara que las solicitudes de revisiones anteriores ya
entregadas permanecen en el journal y se consultan por CLI
con su requestId, visible en cada tarjeta del registro), y a
147 con el segundo ajuste del corrector (parche `0147`: la
línea vive en el estado vacío del registro —dentro de la
caja— y bajo «Registro de entregas» solo cuando hay
solicitudes, para no desplazar la caja vacía medida en la
evidencia R9-22).

Las páginas Borradores y Archivo Studio (HDB-330, R9-16; parche
`0148`) sirven el ciclo de vida multirregistro ya entregado
(HDB-239) sin contrato nuevo: el listado de borradores lee
`/api/drafts`, editar abre la ficha en modo borrador (HDB-314,
HDB-322) y desde ella se promueve la tarea, mientras que degradar
a borrador sigue en la misma ficha; el archivo lista por tipo
(tareas, documentos, decisiones e hitos) con su acción visible de
restauración, y la limpieza de tareas terminadas solo archiva tras
la confirmación explícita de la vista previa (cancelar no archiva
nada). Una restauración rechazada (p. ej. por colisión de destino)
muestra el mensaje del servidor con salida por la propia página y
no restaura en otro lugar. Con la navegación clásica se conservan
las páginas clásicas de borradores y papelera. Con la serie de
HDB-330 el conteo de parches pasa a 148, y a 149 con el ajuste
medido en la evidencia R9-16 (parche `0149`: el título de Archivo
conserva su ancho, el ritmo de cabecera móvil es de 12 px, el
botón de cada fila envuelto en su empujador se alinea a la derecha
también al saltar de línea y el fondo del workspace llega al
borde inferior de la ventana), y a 150 con el ajuste del gesto de
promoción (parche `0150`: la ficha reconoce también por su
identidad `DRAFT-n` al borrador degradado que conserva su estado
de flujo en la carpeta de borradores).

La consola JSON de Agentes (HDB-331, R9-19; parche `0151`)
ejecuta ejemplos declarativos contra la API local existente:
ejemplos generados desde los contratos servidos por el catálogo,
validación de la petición (JSON, operación conocida, parámetros
admitidos y campos obligatorios), previsualización de solo
lectura, confirmación explícita para las escrituras —una sola
aplicación por la ruta ya servida— y salida estructurada enlazada
a la tarea creada o editada. El perfil de solo lectura elegido en
la pestaña Catálogo deniega las escrituras de la consola sin
emitir petición alguna, y una operación sin adaptación de consola
se rechaza sin sustituto local. La consola consulta
`GET /api/code-mode/environment` y expone Code Mode solo cuando
el ejecutor aislado verifica su entorno (podman, versión mínima,
modo rootless e imagen fijada por digest); en caso contrario
declara los motivos estables y no ofrece control alguno de Code
Mode. Ninguna ruta evalúa código en el navegador ni en el proceso
local. Con la serie de HDB-331 el conteo de parches pasa a 151, y a 152 con el ajuste medido en la evidencia R9-19 (parche `0152`: el editor calculaba a 13px/21,45px en el prototipo, la salida lleva su margen superior medido, la ayuda declara la confirmación o revisión y las filas del contrato de la consola se recortan a una línea, quedando el texto completo servido en la pestaña Catálogo), y a 153 con el último ajuste medido en la misma evidencia (parche `0153`: el selector del ejemplo al peso 400 medido en el prototipo, el titular del contrato a 14px y el párrafo de Code Mode acortado). Con la serie de HDB-332 el conteo de parches pasa a 154 (parche `0154`: página Recetas y relevos de Studio servida sobre la API local existente —previsualización sin escrituras de las tres recetas del prototipo sobre el corpus servido, selección por destino, propuestas por proyecto mediante el contrato de cambios compartido, aplicación solo de lo seleccionado con recibos corroborados contra los persistidos y relevos de propuestas de otro actor con la cápsula de contexto— sin motor de recetas nuevo, sin tienda paralela ni ejecución de código en el cliente), y a 155 con el ajuste medido en la evidencia R9-21 (parche `0155`: la descarga de la simulación usa el documento global sin sombrear el parámetro y el formulario de recetas adopta el ritmo medido en el prototipo —separación de 12px entre bloques con los márgenes 6px/12px del párrafo introductorio y titulares a 1,48—). Con la serie de HDB-333 el conteo de parches pasa a 156 (parche `0156`: página Recorridos de Studio servida —rejilla de diez tarjetas del prototipo con acción Empezar, guía contextual sobre el destino real con actor, proyecto y efectos declarados del catálogo de recorridos de HDB-240, cierre con retorno de foco y explicación de la denegación con su alternativa de solo lectura— sin ejecutar mutación alguna desde la guía). Con el ajuste medido en la evidencia R9-26 el conteo de parches pasa a 157 (parche `0157`: la rejilla adopta el ritmo medido en el prototipo —hueco título-intro de 20px en escritorio y 12px en móvil, márgenes 6px/12px de la descripción de cada tarjeta e interlineados a 1,48, con el botón Empezar tras la descripción en lugar de fijado al pie—). Y a 158 con el último ajuste medido en la misma evidencia (parche `0158`: el título de cada tarjeta adopta el interletraje de −0,4px medido en el prototipo). Con la corrección de HDB-339 el conteo de parches pasa a 159 (parche `0159`: la ficha de tarea anuncia `aria-modal` y ahora cicla el foco dentro del panel en Tab/Shift+Tab en lugar de escapar tras `studio-task-save`, reutilizando el patrón del drawer de Agentes de HDB-327; Escape sigue cerrando con retorno de foco al abridor vía `TaskPageLayer`). Y a 160 con la corrección del diálogo anidado de la propia HDB-339 (parche `0160`: la trampa de foco de la ficha sale sin `preventDefault` cuando otro diálogo `aria-modal` está abierto o tiene el foco —la confirmación de archivar vive fuera del subárbol del panel—, dejando que la trampa propia del `Modal` ciclicle ese diálogo; Escape sigue cerrando solo la confirmación con retorno de foco a `studio-task-archive`). Y a 161 con la corrección de HDB-340 (parche `0161`: al cerrar el panel de búsqueda abierto con Ctrl+K sin abridor usable —el foco estaba en `<body>`—, `closeSearch` devuelve el foco al botón Buscar de la cabecera en lugar de enfocarlo sobre el cuerpo; el trigger clásico y un abridor real conservan su prioridad, y todas las vías de cierre pasan por `closeSearch`). Y a 162 con la corrección de HDB-342 (parche `0162`: el envoltorio `TaskPageLayer` suprime la capa `bg-black/25 dark:bg-black/60` solo cuando `coverFrame` —`studioFrame && panel`—, dejando como único velo el `.studio-task-backdrop-fill` `rgba(17,27,55,.34)` de la ficha Studio; la presentación panel clásica conserva la capa como su único velo). Y a 163 con la corrección de HDB-343 (parche `0163`: la cabecera Studio tematiza su fondo bajo la clase `.dark` de `<html>` con el token `--studio-topbar-paper` —`#ffffff` en claro y `#1c2537` en oscuro, valor ya versionado en `.dark .studio-settings-root` del parche `0046`—, redefiniendo los tokens `--studio-topbar-*` con los valores oscuros existentes para la barra, sus botones y su texto; en claro el fondo conserva el blanco actual). Y a 164 con la corrección de HDB-345 (parche `0164`: el transporte web solo reintenta por defecto lecturas seguras (GET/HEAD); una escritura sin respuesta muestra resultado desconocido con oferta de recarga antes de repetir —`task-create-unknown-result` y `task-create-unknown-reload`— y no se reenvia automaticamente; WebMCP y las operaciones por lote, sobre el mismo cliente, quedan cubiertos por el transporte, y las escrituras con fetch directo ya eran de un solo intento; dos altas voluntarias con igual titulo siguen creando dos tareas, sin deduplicar por titulo ni contenido). Y a 165 con la entrega de HDB-346 (parche `0165`: `ApiClient.createTask` genera una clave de intento por envio (`createIntentKey`, con `crypto.randomUUID` y respaldo) que el servidor persiste junto a la tarea creada, por proyecto, actor y operacion; la clave solo se conserva mientras el resultado es desconocido y el cuerpo coincide, asi que reintentar el mismo alta tras la recarga devuelve la tarea ya creada en lugar de duplicarla, y cualquier respuesta recibida cierra el intento y el siguiente alta genera una clave nueva; cubre la GUI, el WebMCP del navegador y la consola de Agentes sobre el mismo cliente, sin deduplicar por titulo). Y a 166 con la correccion de HDB-353 (parche `0166`: la pantalla real de Agentes se sirve en ambos marcos —el contenido se resuelve por capacidad, con el catalogo servido y los permisos efectivos, y el marco Studio/clasico lo elige la preferencia en el shell—; la vista provisional declarada del marco clasico desaparece junto con su ultimo uso al eliminarse `StudioDeclaredView`, el destino agents pasa a ruta real en `studio-frame`, el boton «Ir al agente» del flujo de dependencias navega a la ruta real y un contexto sin permisos efectivos muestra la denegacion explicita `studio-agents-denied`). Y a 167 con la refactorización de HDB-352 (parche `0167`: la proyección de interacción de la tarjeta —disparador Move, panel con Escape y retorno de foco, reordenación por teclado y tooltip de rama— pasa a una única implementación compartida por la tarjeta clásica, cómoda y compacta, y la ficha Studio de tablero y lista, que solo aportan sus clases; el inspector resuelve IDs y etiquetas de hito con un único normalizador para referencias con prefijo `m-`, sin prefijo y con ceros a la izquierda; se elimina el manejador de reordenación anidado sin uso de la columna y tres imports sin leer de la aplicación sin efectos de modulo). Y a 168 con la entrega de HDB-357 (parche `0168`: la navegación pinta la insignia de Archivo y las opciones y recuentos de actor desde `GET /api/board/summary` —un solo documento de contadores y facetas por proyecto visible, invalidado por los eventos existentes `archived-updated` y `drafts-updated`, con los fallos parciales identificados en la interfaz y nunca como cero— en vez de descargar las cuatro colecciones de archivo y las tareas de cada proyecto; el plan de duplicados se refresca cuando cambia el conteo de duplicados del servidor, sin que la página local decida IDs, duplicados ni dependencias; en la exportación estática el resumen se deriva del snapshot publicado y las secciones no publicadas quedan nulas con fallos nombrados). Y a 169 con la entrega de HDB-360 (parche `0169`: el tablero sin filtros lee páginas por cursor de `GET /api/board/cards` por columna con ventana virtualizada —visible más dos filas por lado, foco y posición retenidos, una petición en vuelo con `AbortController`, reinicio ante `reanchored` o 409 y caché acotada de tres páginas por columna—; la columna terminal muestra las últimas N por fecha de cierre (30 por defecto, preferencia personal por proyecto guardada en `localStorage` entre 1 y 500, páginas de 10/20/40) sin pedir más allá del tope y sin mover ningún documento, con enlace al histórico siempre visible; arrastrar a Hecho confirma la transición por el camino de escritura existente y los intervalos mayores que una página se resuelven en el servidor anunciando su alcance; en la exportación estática la paginación es local sobre el snapshot ya descargado y lo declara). Con la corrección goldfish de HDB-360 el mismo parche `0169` suma `SideNavigation.tsx` a su lista de ficheros y corrige tres defectos menores sin cambiar el conteo: la relectura de una página expulsada de la caché pasa por la misma puerta de revisión que el camino principal (reinicio anunciado del recorrido ante mismatch de revisión, `reanchored` o 409, nunca aplicar una página de otro snapshot con el cursor viejo; error de red o servidor con estado recuperable visible en las filas afectadas; mismatch sin `reanchored` entra en fase de error anunciada), la insignia «Needs feedback» se muestra desconocida («—», nunca 0) mientras el corpus está diferido y muestra el conteo real al cargarlo, y la resolución de rango anuncia con precisión su tope de 200 páginas con las filas recorridas cuando el rango queda incompleto. Y a 170 con la entrega de HDB-361 (parche `0170`: la vista Histórico integra tareas terminadas vigentes y archivadas sin duplicar registros sobre páginas por cursor de `/api/history/tasks` con filtros combinados —alcance, texto/ID, responsable, etiqueta e hito—, rango natural por zona declarada o fecha desconocida, y URL compartible con filtros y posición de lectura; el enlace «Ver histórico» del tablero apunta a ella, restaurar desde Archivo la actualiza por el evento existente y la auditoría de eventos queda fuera por falta de diario de transiciones, mostrando cada fila su sello vigente). Y a 171 con la entrega de HDB-362 (parche `0171`: la exportación estática alinea su paginación local con el núcleo compartido de consulta del servidor —terminal como último estado configurado y solo si no es vacío, desempate por el orden numérico de IDs del oráculo con origen y fichero, filas archivadas fechadas solo por su sello de archivo, rechazo 400 de `unknownDate` con rango y de fechas imposibles en lugar de aceptar su rodadura por `Date.UTC`, y tareas archivadas fuera del tablero, y las herramientas WebMCP `board_cards`/`history_tasks` registradas en el bundle delegando en los endpoints paginados de la GUI—; el cursor sigue siendo el local `local:<offset>` declarado, sin ligadura a filtros; la paridad demostrada para la exportación estática es de ALGORITMO sobre fixtures con sellos, origen y rutas (salvo el plegado latino y la precisión de microsegundos por debajo del milisegundo, residuales declarados), y el export real actual degrada frente a esa prueba como limitación declarada: su serializador no emite sellos de cierre ni de archivo, ni origen ni rutas, y el exportador publica solo tareas activas, sin archivadas, así que sobre un export real el alcance archivado queda vacío y las fechas de cierre y archivo se leen como desconocidas; un cursor local fuera de rango es un error 400 en vez de una página vacía muda, y las herramientas WebMCP validan limit y tzOffsetMinutes en lugar de recortarlos).

## Avisos transitivos del grafo JS (HDB-277)

El grafo siguiente es el del cliente realmente empaquetado: se reconstruye
desde las fuentes parcheadas del snapshot fijado con el metafile de Bun
sobre `src/web/main.tsx` (1 008 módulos de entrada, 136 paquetes bajo
`node_modules` en 137 entradas nombre+versión: `unist-util-visit` viaja en
dos versiones empaquetadas, la 5.2.0 de nivel superior y copias 5.0.0
anidadas), sin red y sin tocar el checkout del oráculo. Cada línea
da paquete, versión instalada, licencia declarada en su `package.json` y
autor (del mismo `package.json` o, si falta, de la primera línea de
copyright de su texto de licencia). El control de
`scripts/rebuild_web_bundle.py` recalcula este grafo en cada rebuild y
rechaza el bundle si una línea falta en este fichero o en la sección
About del JS construido, si un paquete no declara licencia, o si el texto
MIT u OFL deja de coincidir con el snapshot. Hallazgo declarado, no
forzado: `boolbase@1.0.0` declara ISC en su `package.json` pero el paquete
fijado no distribuye ningún texto de licencia (ni fichero LICENSE ni
sección en su README); su línea lo dice explícitamente. Las licencias con
alternativa se conservan tal cual las declara cada paquete.

- @babel/runtime@7.29.14 — MIT — The Babel Team (https://babel.dev/team)
- @floating-ui/core@1.8.0 — MIT — atomiks
- @floating-ui/dom@1.7.6 — MIT — atomiks
- @floating-ui/utils@0.2.12 — MIT — atomiks
- @uiw/copy-to-clipboard@1.0.21 — MIT — Kenny Wang
- @uiw/react-markdown-preview@5.2.1 — MIT — kenny wang <wowohoo@qq.com>
- @uiw/react-md-editor@4.2.4 — MIT — kenny wang <wowohoo@qq.com>
- @ungap/structured-clone@1.4.0 — ISC — Andrea Giammarchi
- bail@2.0.2 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- bcp-47-match@2.0.3 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- boolbase@1.0.0 — ISC — Felix Boehm <me@feedic.com> (declared in package.json; no license text shipped in the pinned package)
- ccount@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- character-entities-html4@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- character-entities-legacy@3.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- character-reference-invalid@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- clsx@2.1.1 — MIT — Luke Edwards
- comma-separated-tokens@2.0.3 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- css-selector-parser@3.3.0 — MIT — Marat Dulin
- debug@4.4.3 — MIT — Josh Junon (https://github.com/qix-)
- decode-named-character-reference@1.3.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- dequal@2.0.3 — MIT — Luke Edwards
- devlop@1.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- direction@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- entities@9.0.0 — BSD-2-Clause — Felix Boehm <me@feedic.com>
- escape-string-regexp@5.0.0 — MIT — Sindre Sorhus
- estree-util-is-identifier-name@3.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- extend@3.0.2 — MIT — Stefan Thomas <justmoon@members.fsf.org> (http://www.justmoon.net)
- fuse.js@7.5.0 — Apache-2.0 — Kiro Risk
- github-slugger@2.0.0 — ISC — Dan Flettre <flettre@gmail.com>
- hast-util-from-html@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-from-parse5@8.0.4 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-has-property@3.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-heading-rank@3.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-is-element@3.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-parse-selector@4.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-raw@9.2.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-select@6.0.4 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-to-html@9.0.7 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-to-jsx-runtime@2.3.7 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-to-parse5@8.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-to-string@3.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hast-util-whitespace@3.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- hastscript@9.0.3 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- html-url-attributes@3.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- html-void-elements@3.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- inline-style-parser@0.2.9 — MIT — Copyright (c) 2012 TJ Holowaychuk <tj@vision-media.ca>
- is-alphabetical@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- is-alphanumerical@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- is-decimal@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- is-hexadecimal@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- is-plain-obj@4.1.0 — MIT — Sindre Sorhus
- longest-streak@3.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- markdown-table@3.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-find-and-replace@3.0.4 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-from-markdown@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-gfm@3.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-gfm-autolink-literal@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-gfm-footnote@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-gfm-strikethrough@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-gfm-table@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-gfm-task-list-item@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-phrasing@4.1.0 — MIT — Victor Felder <victor@draft.li> (https://draft.li)
- mdast-util-to-hast@13.2.2 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-to-markdown@2.2.3 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mdast-util-to-string@4.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- mermaid@12.3.0 — MIT — Knut Sveidqvist
- micromark@4.0.3 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-core-commonmark@2.0.4 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-extension-gfm@3.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-extension-gfm-autolink-literal@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-extension-gfm-footnote@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-extension-gfm-strikethrough@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-extension-gfm-table@2.1.2 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-extension-gfm-task-list-item@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-factory-destination@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-factory-label@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-factory-space@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-factory-title@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-factory-whitespace@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-character@2.1.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-chunked@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-classify-character@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-combine-extensions@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-decode-numeric-character-reference@2.0.2 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-decode-string@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-edit-map@1.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-html-tag-name@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-normalize-identifier@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-resolve-all@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-sanitize-uri@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-subtokenize@2.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- micromark-util-symbol@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- ms@2.1.3 — MIT — Copyright (c) 2020 Vercel, Inc.
- nth-check@2.1.1 — BSD-2-Clause — Felix Boehm <me@feedic.com>
- parse-entities@4.0.2 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- parse-numeric-range@1.3.0 — ISC — Euan Kemp
- parse5@8.1.1 — MIT — Ivan Nikulin <ifaaan@gmail.com> (https://github.com/inikulin)
- property-information@7.2.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- react@19.3.1 — MIT — Copyright (c) Meta Platforms, Inc. and affiliates.
- react-dom@19.3.1 — MIT — Copyright (c) Meta Platforms, Inc. and affiliates.
- react-markdown@10.1.0 — MIT — Espen Hovlandsdal <espen@hovlandsdal.com>
- react-router@7.18.6 — MIT — Remix Software <hello@remix.run>
- react-router-dom@7.18.6 — MIT — Remix Software <hello@remix.run>
- react-tooltip@6.0.13 — MIT — ReactTooltip
- refractor@5.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- rehype@13.0.2 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- rehype-attr@4.0.2 — MIT — Kenny Wong <wowohoo@qq.com>
- rehype-autolink-headings@7.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- rehype-ignore@2.0.3 — MIT — Kenny Wong <wowohoo@qq.com>
- rehype-parse@9.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- rehype-prism-plus@2.0.2 — MIT — Timothy Lin <timothy0336@hotmail.com> (https://timlrx.com)
- rehype-raw@7.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- rehype-rewrite@4.0.4 — MIT — Kenny Wong <wowohoo@qq.com>
- rehype-slug@6.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- rehype-stringify@10.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- remark-gfm@4.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- remark-github-blockquote-alert@1.3.1 — MIT — Kenny Wong <wowohoo@qq.com>
- remark-parse@11.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- remark-rehype@11.1.2 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- scheduler@0.28.0 — MIT — Copyright (c) Meta Platforms, Inc. and affiliates.
- space-separated-tokens@2.0.2 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- stringify-entities@4.0.4 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- style-to-object@2.0.2 — MIT — Mark <mark@remarkablemark.org>
- trim-lines@3.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- trough@2.2.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- unified@11.0.5 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- unist-util-filter@5.0.1 — MIT — Eugene Sharygin <eush77@gmail.com>
- unist-util-is@6.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- unist-util-position@5.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- unist-util-stringify-position@4.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- unist-util-visit@5.0.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- unist-util-visit@5.2.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- unist-util-visit-parents@6.1.0 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- vfile@6.0.3 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- vfile-location@5.0.4 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- vfile-message@4.0.4 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- web-namespaces@2.0.1 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)
- zwitch@2.0.4 — MIT — Titus Wormer <tituswormer@gmail.com> (https://wooorm.com)

## Dónde viajan estos avisos (HDB-277)

- **En el binario (y por tanto en toda descarga del programa):** este
  `NOTICE.md` y `Geist-OFL.txt` van embebidos (`include_bytes!` en
  `src/interfaces/web_assets.rs`, igual que el bundle) y se sirven sin red
  en `/legal/NOTICE-web.md` y `/legal/Geist-OFL.txt`.
- **En la descarga web (exportación estática `browser export`):**
  `export_files()` incluye además `NOTICE-web.md` y `Geist-OFL.txt` en la
  raíz del sitio exportado, junto al shell y sus assets.
- **En la instalación local:** `packaging/install.sh` instala
  `LICENSE`, `NOTICE-web.md` y `Geist-OFL.txt` bajo
  `<prefijo>/share/hodei-boards/legal/`.
- **En la imagen OCI** construida desde la fuente
  (`deploy/oci/Dockerfile`): los tres textos quedan en
  `/usr/local/share/hodei-boards/legal/`; la variante que solo copia el
  binario los lleva igualmente dentro del binario y los sirve en las rutas `/legal/` anteriores.
- **En la pantalla Acerca de (Ajustes → About de la GUI):** el parche
  `0014` incrusta los tres textos en el JS servido (sección About con
  `data-testid` `settings-about`, `settings-about-mit`,
  `settings-about-ofl` y `settings-about-transitive`), así que se leen
  también en el sitio exportado sin servidor. Sin secretos y sin red.
