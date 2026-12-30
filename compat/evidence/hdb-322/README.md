# HDB-322 — Editar documentación enlazada sin perder la revisión (R9-13)

Veredicto de producto: **FAIL** (numérico). Integridad del arnés: **PASS**.
La página Documentos y su editor funcionan contra el binario Rust con la
cerca de revisión activa (recorridos y negativo concurrente en verde), los
bordes y los colores planos cumplen en los seis casos, pero el porcentaje
de píxeles sobre el umbral RGB 32 supera el 1 % de AC5 en las seis regiones.
El exceso queda descompuesto por elemento en `receipt.json`
(`element_slices`, con resto reconciliado) y acotado en las excepciones del
recibo: suelo del rasterizador del kit en el textarea (4908 px medidos
kit-contra-local; en móvil ese suelo ya es el 1,492 %) y residuo de
antialiasing de glifos en posiciones fraccionarias (desplazamientos de
bordes medidos ≤2,05 px en escritorio y ≤3,39 px en móvil). Cada afirmación
de cotejo corresponde a lo asertado de verdad: los bordes se asertan sobre
`DOCS_EDGE_KEYS`/`EDITAR_EDGE_KEYS` (fuera quedan `title_row`,
`markdown_btn`/`edit_btn` en su borde izquierdo y `reader_box` en altura,
declarados como dato); el anillo de foco se iguala en geometría y color
medidos (3 px `#9487ff`, offset 2 px) y su residuo vive en los slices.

## Qué se entrega

- **Rust**: la lectura de documento sirve `revision` (SHA-256 de los bytes
  del fichero, la misma cerca que `expectedRevision` exige al guardar) en
  `GET /api/docs/{id}`, `GET /api/doc/{id}` (fichero y canónico) y en las
  respuestas de crear/actualizar. Sin almacén ni formato paralelos.
- **Web (parches 0080–0092)**: página Documentos Studio en las rutas
  `documentation` y `documentation/:id/:title?` — índice por carpetas con
  búsqueda y «Solo archivo», lector con chip de código y huella
  `rev <7 hex>`, descarga Markdown, Editar/Archivar, lista «Relaciones ·
  N» de tareas enlazadas (clic → ficha), y panel editor lateral con título,
  carpeta opcional, herramientas Markdown, vista dividida/texto/vista
  previa y «Vincular tareas y documentos» (enlaza/desenlaza con la lista
  `documentation` completa cercada por la revisión fresca de la tarea: la
  ruta HTTP de tareas ignora `addDocumentation`/`removeDocumentation` y
  respondería 200 sin enlazar, verificado por API en laboratorio). El
  guardado envía `expectedRevision`; tras un 200 relee el documento y solo
  entonces anuncia el guardado (sin éxito falso). Ante un 409 conserva los
  dos textos en el panel con resolución explícita (guardar el propio sobre
  el servidor o descartarlo y cargar el del servidor).

## Tabla estado × tamaño (región entregada, corrida 2 = corrida 1)

| Caso | Tamaño | % >32 | px | Presupuesto 1 % | Bordes máx | Planos máx | Veredicto |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| docs | 1440×900 | 2,533 | 27 492 | 10 854 | 2,05 px | 0 | DIFERENCIA |
| editar | 1440×900 | 1,547 | 13 642 | 8 820 | 2,00 px | 0 | DIFERENCIA |
| docs | 1280×720 | 2,604 | 19 608 | 7 531 | 2,05 px | 0 | DIFERENCIA |
| editar | 1280×720 | 1,933 | 13 642 | 7 056 | 2,00 px | 0 | DIFERENCIA |
| docs | 390×844 | 5,917 | 19 477 | 3 292 | 3,33 px | 0 | DIFERENCIA |
| editar | 390×844 | 4,470 | 14 713 | 3 292 | 3,39 px | 0 | DIFERENCIA |

Regiones: `docs` = contenido `x=[234,W)` escritorio / `x=[0,W)` móvil;
`editar` = panel `x=[W-980,W)` escritorio / completo en móvil; `y=[0,H)`.
Tolerancias de borde de AC5: 4 px escritorio, 6 px móvil (cumplidas);
planos ±5 RGB (cumplidas). El suelo del kit en `editar` (kit contra
prototipo local: 4908 px en escritorio, 4912 px en móvil) se mide en
`visual.same_rasterizer_kit_vs_local` del recibo.

## Recorridos ejecutados (navegador real contra el binario Rust)

- `indice_y_lectura`: «2 documentos», carpetas Guías/Operaciones, chip
  `HOD-DOC-1`, huella `rev` igual a la servida por API, selección de
  `doc-2` y vuelta, búsqueda por URL con limpieza.
- `documento_a_tarea`: fila `HOD-101` en Relaciones (href
  `/projects/hod/board/HOD-101/...`) abre la ficha; Escape vuelve a
  Documentos.
- `tarea_a_documento`: ficha de HOD-101 → pestaña Expediente →
  `studio-expediente-doc-<id>` abre el lector del documento.
- `crear_y_enlazar_hod101`: «Nuevo documento» → editor (título, carpeta
  Guías, Markdown) → Guardar anuncia tras releer; `doc view` por CLI
  iguala el cuerpo enviado byte a byte (`37399545…`); enlazar HOD-101
  desde el editor se ve por API (`documentation` incluye `doc-3`) y el
  diff de árbol persistido toca solo el documento nuevo y la tarea.
- `editar_y_recarga`: editar `doc-2`, guardar, recargar la página; el
  lector releído muestra la marca, la API devuelve el texto enviado
  (salvo la normalización declarada del salto final) y `doc view` por CLI
  iguala lo enviado byte a byte (`0cecc7ac…`). Solo cambió ese fichero.
- `concurrencia_conserva_ambos` (negativo obligatorio): con el editor
  abierto sobre `doc-2`, una escritura concurrente por CLI
  (`doc update --content` marca A) mientras el editor teclea la marca B;
  al guardar, la petición PUT responde **409** (registrada), no aparece
  aviso de guardado, el disco sigue en A (`doc view`), y el panel conserva
  ambos textos visibles. La resolución «Guardar mi texto sobre el
  servidor» reescribe B y el CLI lo contrasta (`fe51419c…` en ambos).
- `cancelar_sin_escritura`: teclear y Cancelar deja el árbol idéntico.
- `movil_edicion`: a 390 el editor abre completo en el viewport, el
  textarea no se recorta y no hay desbordamiento horizontal.
- `clasico_renderiza`: con el marco Studio apagado, Documentos sigue
  renderizando el lector.

Contrato directo por API (`negatives_api`, todo verdadero): el GET sirve
la revisión igual al SHA-256 del fichero en disco; un PUT con revisión
obsoleta responde 409 sin escribir un byte; el PUT cercado responde 200,
rota la revisión y su cuerpo se contrasta por CLI; el PUT sin revisión
conserva la escritura heredada sin cerca.

## Focales persistidos

`capability-traversal.txt`: `document_revision` (la cerca servida, el 409
sin escritura y la rotación; con la corrección goldfish, también los
bytes ilegibles en la ventana de actualización) y `capability_traversal`
s24 (manifiesto del bundle con 92 parches, `all_match: true`). El rebuild
del bundle con `scripts/rebuild_web_bundle.py` (sin escribir) sale 0 y
byte-idéntico.

## NOT_RUN honestos

Lector de pantalla real (sin SR en el entorno; evidencia de foco, teclado
y ARIA en los recorridos); perfil hosted (la cerca y la puerta por
registro las cubren los focales Rust `document_revision`/`library_import`;
este arnés de navegador es local); modo de un solo proyecto (la evidencia
visual y de recorridos es sobre la copia workspace de laboratorio);
diagramas Mermaid en el contenido (el pie del editor declara «sin HTML ni
diagramas» como el prototipo); corrección independiente de la revisión de
excepciones (pendiente: esta es la primera evidencia de R9-13).

## Correcciones goldfish (dictamen APTO CON SALVEDADES)

El veredicto visual **FAIL se mantiene tal cual** (suelo del kit medido
en `editar-390`: 1,492 % sobre el 1 % por sí solo; residuo AA acotado):
ninguna corrección persigue el numérico y no se ha re-medido.

1. **Cerca fail-open cerrada (Rust):** en `update_document`
   (`documents/lifecycle.rs`), con `expected_revision` presente y sin
   bytes originales legibles en la ventana, el update ahora devuelve
   `Conflict` (409) en vez de saltarse la cerca y recrear el fichero.
   Focal `document_revision` nuevo y ejecutado: bytes con UTF-8
   inválido tras la carátula (el listado los decodifica con pérdida y
   resuelve el documento, pero la relectura estricta falla) → PUT
   cercado 409 sin escribir un byte. Nota honesta: borrar el fichero
   *entre peticiones* responde 404 en la resolución previa a la cerca
   (también sin recrear); el 409 cubre la ventana interna entre la
   resolución y la relectura, ejercitada aquí vía bytes ilegibles.
2. **CAS tardío a 409 (Rust):** `MutationError::TaskChanged` mapea
   ahora a `DocumentError::Conflict` en la conversión de
   `documents.rs` (los demás `Validation` no cambian). Nota honesta:
   ese camino solo se alcanza por la carrera entre la cerca inicial y
   la escritura atómica; no hay cobertura determinista ejecutada de
   él y no se afirma ninguna — queda el mapeo mínimo.
3. **Fail-closed web (parche 0092):** sin revisión servida, el panel
   se niega a guardar el documento y a enlazar o desenlazar,
   con error visible; nunca envía la ausencia como escritura
   libre. Eliminados los fallbacks `fresh.revision ?? task.revision`
   y la cerca indefinida al guardar. En la API viva la revisión
   siempre se sirve, así que el flujo normal no cambia.
4. **Contraste del enlace (parche 0092):** tras el 200 del enlace se
   relee la tarea y se contrasta que `documentation` refleja lo
   enviado antes de mantenerlo (si no, se muestra la lista del
   servidor con error visible), y el toggle marca `busy` durante la
   operación (la casilla queda deshabilitada; un doble toggle rápido
   ya no deshace visualmente al ganador). Bundle reconstruido:
   `all_match: true`, 92 parches, JS 7 657 832 bytes
   (`4b50c234…`), CSS sin cambios; conteo de `capability_traversal`
   actualizado a 92 y focal s24 ejecutado y persistido.
5. **NOTICE (documentación):** el párrafo HDB-322 ya no describe
   `addDocumentation`/`removeDocumentation`: el enlace se hace por la
   lista `documentation` completa reescrita y cercada por la tarea, y
   el resumen de la serie llega hasta el `0092`. `NOTICE.md` queda
   además registrado en `manifest.json` (`assets.NOTICE.md`, ruta
   `/legal/NOTICE-web.md`) con su SHA-256, vía una extensión mínima
   del script de rebuild; la tabla de huellas del aviso refleja el JS
   del `0092`.

Comportamiento local intacto: `document_revision` (2 tests) y
`capability_traversal` s24 (1 test) en verde tras las correcciones;
rebuild del bundle en dos pasadas con salida 0.

## Reproducir

```bash
HDB322_KIT=/tmp/muse-r9-85Tbsb python3 compat/runner/hdb322_receipt.py \
  --binary <target>/release/hodei-boards --strict-product  # exit 1: veredicto FAIL honesto
python3 compat/runner/hdb322_receipt.py --verify compat/evidence/hdb-322/receipt.json
python3 compat/runner/hdb322_receipt.py --self-test
```
