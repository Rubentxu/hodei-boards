# HDB-321 — R9-12 Biblioteca transversal e importación Markdown

Veredictos separados, como en HDB-314/317/318/319/320:

| Veredicto | Valor | Qué exige |
| --- | --- | --- |
| Integridad del arnés | **PASS** | 138/138 referencias verificadas por SHA-256 contra `Visual.csv` (0 alteradas, 0 ausentes); semilla CLI sin discrepancias en ambas corridas (16 tareas); determinismo run1/run2 en los 6 casos (Δpct = 0,000 en todos); recorridos y negativos de API ejecutados sin errores de página; aislamiento (memoria de la persona intacta, `git status` fuera de evidencia sin cambios, workdir temporal retirado). |
| Producto (numérico R9-12) | **PASS** | Las 2 regiones entregadas dentro de tolerancia en dos corridas: bordes ≤ 4 px CSS (≤ 6 en móvil; máximo medido 1,77 px en `importar` y 0,0 en `library` sobre `edge_deltas`), colores planos ±5 RGB (máximo medido 0) y ≤ 1 % de píxeles con diferencia máxima RGB > 32 (máximo medido 0,437 %). |

El `receipt.json` (con su `receipt_sha256` recomputable) lleva
además los landmarks del prototipo renderizado localmente, el
manifiesto de referencias y el volcado API+CLI del estado de
biblioteca sembrado. La salida del focal está en
`capability-traversal.txt` (1 passed; el conteo de parches del
manifiesto pasa a 79). El contrato HTTP de importación es de
HDB-321 (abajo, «Superficie»).

Comandos (desde la raíz del repo, con el kit R9 extraído):

```bash
HDB321_KIT=/tmp/muse-r9-85Tbsb python3 compat/runner/hdb321_receipt.py
python3 compat/runner/hdb321_receipt.py --verify compat/evidence/hdb-321/receipt.json
python3 compat/runner/hdb321_receipt.py --self-test
cargo test -j2 -p hodei-boards --test capability_traversal \
  s24_studio_continuity_52_catalog_and_negative_controls \
  --locked --offline -- --exact --nocapture
```

`--verify` y `--self-test` se ejecutaron sobre esta evidencia:
verify PASS (self-hash y manifiesto 138/138), self-test PASS
(recibo falsificado detectado, referencia sustituida detectada,
comparador de región y slices reconciliados).

## Superficie (qué se entrega)

- Página Biblioteca Studio: la ruta `library` deja de ser la
  vista declarada R9-12 (`declaredTask: null` en
  `studio-frame.ts`) y renderiza la biblioteca transversal
  (`StudioLibrary`): lee por proyecto
  `GET /api/work/library` (documentos, decisiones y
  referencias/adjuntos de las tareas) y
  `GET /api/tasks?crossBranch=true` (conteos de tareas enlazadas
  y archivos modificados) y agrupa en tarjetas por proyecto y
  tipo (Documentos/Decisiones) con la línea meta
  carpeta-o-tipo/estado y número real de tareas enlazadas, un
  buscador por título y carpeta/estado que vive en la URL
  (`?q=`, así volver conserva el contexto), enlaces de cada
  registro a su página real en el proyecto propietario (anclas
  completas, como Cartera cruza proyectos) y la sección
  «Archivos y referencias de las tareas» con apertura de la
  tarea propietaria y descargas de adjuntos en custodia por sus
  rutas existentes. Un proyecto ilegible conserva su tarjeta con
  el error real; sin registros se muestra «Sin registros».
- Importación Markdown con vista previa: diálogo lateral
  (`Importar documento`) en dos pasos —proyecto destino y
  archivo (`.md`/`.txt`/`.markdown`, ≤ 256 KiB, UTF-8 válido,
  no vacío) y vista previa con el título editable y el contenido
  exacto que se enviará—. Escribe a través del contrato nuevo y
  mínimo `POST /api/work/library/import`
  (`crates/hodei-boards/src/interfaces/local_api.rs`, commit de
  API): mismo `DocumentStore` y serialización gestionada que la
  creación de documentos, sin almacén paralelo ni formatos
  propios. Valida antes de escribir (título, contenido ≤ 256 KiB
  no vacío, tipo del vocabulario de documentos) y, ante un título
  gestionado repetido (recortado, sin distinguir mayúsculas),
  exige destino explícito: `destination=create` crea un documento
  nuevo; `destination=replace` con `replaceId` reemplaza el
  existente con la revisión SHA-256 del fichero como cerca dentro
  del almacén. Sin destino responde 409 con
  `existingId`/`existingTitle`/`existingPath` y no escribe nada.
  En el perfil hosted la identidad del duplicado solo se revela
  tras la puerta de escritura por registro (confinamiento
  canónico incluido): sin permiso responde el 404 uniforme sin
  identidad ni escritura, también ante `replaceId` erróneo y ante
  título ausente con `destination=replace`; esa puerta la cubre
  el focal Rust `library_import`. El parche `0079` corrige el
  `href` de la tarea en «Archivos y referencias» (el `useHref`
  de `TaskLink` duplicaba el prefijo por proyecto; el clic ya
  abría el panel correcto y sigue abriéndolo).
- Parches web `0075`–`0079` en
  `crates/hodei-boards/assets/web/patches/` (nombres enumerados
  en `web/NOTICE.md`); bundle regenerado con
  `scripts/rebuild_web_bundle.py --write-assets`
  (`all_match: true`, 79 parches, JS +14 696 bytes y CSS
  +2 958 bytes sobre la serie de HDB-320).

## Regiones entregadas (AC4/AC5)

- `library`: la página Biblioteca completa (resumen con
  buscador e Importar Markdown, tarjetas por proyecto,
  referencias) — x=[234, W) en escritorio (el rail es R9-02),
  x=[0, W) en móvil; y=[0, H).
- `importar`: el panel lateral Importar documento en su estado
  inicial (proyecto, texto y selector de archivo) —
  x=[W−540, W) en escritorio, x=[0, W) en móvil; y=[0, H).

| Estado | Tamaño | % >32 | Píxeles | Región (px) | Bordes máx | Planos máx |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| library | 1440×900 | 0,437 % | 4 742 | 1 085 400 | 0,0 px | 0 |
| importar | 1440×900 | 0,256 % | 1 245 | 486 000 | 1,77 px | 0 |
| library | 1280×720 | 0,289 % | 2 179 | 753 120 | 0,0 px | 0 |
| importar | 1280×720 | 0,320 % | 1 245 | 388 800 | 1,77 px | 0 |
| library | 390×844 | 0,382 % | 1 258 | 329 160 | 0,0 px | 0 |
| importar | 390×844 | 0,378 % | 1 245 | 329 160 | 1,77 px | 0 |

Las cifras son las de run2, la corrida persistida en las PNG de
este directorio y en el recibo (run1 idéntica al píxel: Δpct =
0,000 en los 6 casos). La columna «Bordes máx» cubre solo los
rects de `LIBRARY_EDGE_KEYS` / `IMPORTAR_EDGE_KEYS`: el ancho de
la línea meta del primer documento no forma parte de ese
conjunto (su texto difiere por datos: la excepción 2), y el
buscador —solo candidato, sin rect en el prototipo— no tiene
delta homólogo; su coste se mide en el slice `resumen` y en el
inventario de controles. Sin controles ausentes en ningún caso;
fuera de región en 1280×720 quedan `panel`, `refs_box` y
`refs_code` de la biblioteca, y en 390×844 además las tarjetas
PK/ND y los titulares de referencias: la página hace scroll y
nada está recortado, simplemente no cae en el viewport capturado.

### Descomposición por elemento (element_slices)

Cada píxel sobre el umbral se atribuye al primer rect del
prototipo que lo contiene, en orden de grupos; grupos + resto
reconcilian exacto con el total de cada región. En run2:

| Caso | Grupos con coste | Resto |
| --- | --- | --- |
| library 1440 | tarjeta_hod 845, tarjeta_pk 265, tarjeta_nd 265, caja_referencias 2 563 | 804 |
| importar 1440 | archivo 1 245 | 0 |
| library 1280 | tarjeta_hod 845, tarjeta_pk 265, tarjeta_nd 265 | 804 |
| importar 1280 | archivo 1 245 | 0 |
| library 390 | tarjeta_hod 845, tarjeta_pk 265 | 148 |
| importar 390 | archivo 1 245 | 0 |

- `archivo` (1 245 px en los tres tamaños, idéntico): el botón
  nativo «Choose File» del prototipo, con su cromo gris de
  Chromium, frente al texto sin envoltorio del input candidato
  (el preflight retira el cromo del pseudo-elemento); el rect,
  el texto y la posición coinciden (borde medido 1,77 px). Es
  presentación del control nativo, no dato.
- `caja_referencias` (2 563 px solo en 1440): es exactamente la
  base del rasterizador medida sin candidato (kit contra
  prototipo local en el mismo Chromium: 2 563 px, todos dentro
  de este rect; el resto del caso mide 0). El candidato clava el
  render local; el coste es del entorno de captura del kit.
- `tarjeta_*` (845/265/265): las líneas meta. El prototipo
  pinta «carpeta · r1 · 10 tareas»; el candidato, sin contador
  de revisiones en el contrato Rust, pinta «carpeta · 9 tareas»
  en doc-1 de HOD: la semilla enlaza 11 tareas a ese documento,
  pero la API excluye la draft (HOD-114), la archivada
  (HOD-115) y la subtarea (HOD-116), así que sirve 9; el
  prototipo cuenta 10 sobre su base embebida. Dato, no
  presentación; queda dentro del 1 % sin necesidad de
  excepción de umbral.
- Resto (804 px en 1440/1280, 148 en 390): coincide píxel a
  píxel con la banda `cabecera` (inferencia causal apoyada en
  `bands`, no medición del slicer): la cabecera compartida
  sobre el título (y = 24–36: «Modo local»/«Demo local»,
  «Hodei Boards»/«Todos los proyectos» y botones con caja o
  desnudos), fuera de los rects de slice de `library` (el rect
  `head` no es grupo allí). El buscador candidato no aporta
  nada: la banda `resumen`, que contiene su rect, mide 0.

## Recorridos ejecutados (navegador real, copia workspace)

Todos PASS, sin errores de página:

- `buscar_y_agrupar`: resumen «5 registros activos en 3
  proyectos», 3 tarjetas con los documentos y la decisión
  sembrados, códigos de HOD-101 exactos; buscar «Consola» deja
  solo el documento de PK y vacía HOD; al limpiar se restaura.
- `enlace_origen_y_volver`: con `?q=Guía` activo, el enlace del
  documento abre su detalle real
  (`/projects/hod/documentation/1/...` con el título visible) y
  Atrás restaura la biblioteca con el buscador intacto.
- `importar_abrir_y_volver`: importar «Nota R9-12.md» en
  PipelineK (la vista previa es byte a byte el archivo; el
  título sale del nombre); aparece `doc-2` en PK, se abre su
  detalle y se vuelve; se abre HOD-101 desde «Archivos y
  referencias» (panel con el título guardado) y se vuelve
  (Escape, biblioteca intacta). Contrastes persistidos:
  SHA-256 del origen `3644053b…`, de `rawContent` `b81eb789…`
  (idéntico al origen salvo el salto de línea final que retira
  el parseo gestionado, declarado), cuerpo tras la cabecera en
  `doc view` de la CLI idéntico al origen; el diff de árbol del
  workspace completo contiene una sola clave nueva:
  `project-pk/backlog/docs/doc-2 - Nota-R9-12.md` (bytes y
  proyecto destino contrastados contra la fuente y contra la
  copia).
- `duplicado_destino_explicito`: importar con el título
  «Guía de revisión de cambios» en HOD muestra el aviso y deja
  el botón deshabilitado sin elección (árbol idéntico antes de
  elegir); al elegir «Reemplazar el existente» importa sobre
  `doc-1` (misma clave, sin id nuevo; el conteo de documentos de
  HOD sigue en 2), con el cuerpo contrastado por CLI byte a
  byte (`cli_body_equals_replacement: true`) y el salto final
  normalizado como arriba.
- `cancelar_sin_escritura`: cancelar tras la vista previa deja
  el árbol del workspace idéntico por SHA (0 claves cambiadas).
- `rechazados_sin_escritura`: archivo > 256 KiB («El archivo
  supera el límite de 256 KiB.»), extensión no Markdown
  («El archivo debe ser Markdown o texto (.md, .txt,
  .markdown).») e UTF-8 inválido («El archivo no contiene texto
  UTF-8 válido.»), cada uno con el árbol idéntico.
- `tarea_desde_referencias`: el botón de HOD-101 abre su panel
  y su `href` lleva un solo prefijo
  (`/projects/hod/board/HOD-101/…`, parche `0079`).
- `clasico_renderiza`: con el marco Studio apagado, la ruta
  sigue renderizando la biblioteca (3 tarjetas).

## Negativos por API (contrato directo, tras los recorridos)

Todos PASS (`negatives_api.checks`, 15/15): título repetido sin
destino → 409 con `existingId` de HOD `doc-1` y cero escritura;
`destination=replace` con `replaceId` erróneo → 409 y cero
escritura; `destination=replace` sin `replaceId` → 400 y título
vacío → 400, ambos con cero escritura (árbol del workspace
completo antes/después); contenido > 256 KiB, vacío y tipo
inválido → 400 y cero escritura; `destination=create` explícito
con el mismo título → 201 con id nuevo y cuerpo contrastado por
CLI byte a byte; y dos altas explícitas por API —CRLF y BOM
inicial como carácter U+FEFF— con el cuerpo contrastado por CLI
byte a byte (SHA-256 del origen y del cuerpo en el recibo).

## Semilla y ajuste declarado

La semilla compartida (`hdb308_seed.build_seed`) crea los
documentos sin importar el campo `folder` de `semilla.json`
(quedan en la raíz de `docs/`). Como la línea meta lee la
carpeta desde la subruta del documento, el arnés la completa
por CLI sobre la copia master antes de capturar
(`doc update <id> --path <folder> --type guide` para Guías ×3 y
Operaciones ×1; comandos y salidas en
`seed.library_folder_adjustment` del recibo). Es el mismo tipo
de ajuste de arnés que HDB-320 declaró para las dependencias
cruzadas: la biblioteca no inventa carpetas, las lee.

## Excepciones propuestas (revisión independiente)

Las mismas del campo `exceptions` del recibo. En síntesis:

1. Buscador solo candidato (AC1 lo exige y el prototipo no lo
   trae): comparte la fila de resumen sin alterar su altura en
   escritorio y con rejilla propia en móvil; se mide en el
   inventario de controles y en el slice `resumen`, no en
   bordes. Revisar como excepción de alcance.
2. Segmento «· rN» omitido: el contrato Rust no guarda contador
   de revisiones (dato). El coste medido vive en los slices de
   tarjeta (845/265/265 px) y el conteo de tareas es el real
   servido por la API: doc-1 de HOD enlaza 11 en la semilla y,
   excluidas draft, archivada y subtarea, se pintan 9 frente a
   las 10 de la base embebida del prototipo.
3. Validado en las tres matrices (1440×900, 1280×720, 390×844)
   contra `Visual.csv` y `Recorridos.csv` (R9-12: 6 filas
   visuales); el cromo del botón nativo de archivo (slice
   `archivo`, 1 245 px) y la base de rasterizador del kit en
   `caja_referencias` (2 563 px, medida sin candidato) quedan
   descompuestos arriba.

## NOT_RUN honesto

- Lector de pantalla real (sin SR en el entorno; evidencia de
  foco, teclado y ARIA de los recorridos).
- Pintura del anillo de foco como afirmación pixel (la regla
  `:focus-visible` heredada no se aserta en raster).
- Arrastrar y soltar sobre el diálogo: la vía del prototipo es
  el input de archivo; el drop no se ejercita.
- Perfil hosted del endpoint de importación en el navegador
  (la puerta por registro ante duplicados sí la cubre el focal
  Rust `library_import`: sin permiso, 404 uniforme; este arnés
  de navegador sigue siendo local).
- Modo de un solo proyecto: la página lee el proyecto servido
  con la misma maqueta; la evidencia visual y de recorridos es
  sobre la copia workspace de laboratorio.
- Corrección medida de la revisión independiente: pendiente
  (esta corrida es la primera evidencia de R9-12).

## Riesgos

- El título repetido se detecta sobre documentos gestionados
  del proyecto destino (sin distinguir mayúsculas); un
  documento de tipo fichero con el mismo título visible no
  bloquea la importación, que siempre crea un gestionado.
- Reemplazar conserva id, título, ruta, tipo (salvo tipo
  explícito), etiquetas y fecha de creación, y actualiza la de
  modificación. La serialización gestionada añade la cabecera
  frontmatter y un salto final si el contenido no lo trae:
  `rawContent` llega sin el salto final y el cuerpo en disco es
  idéntico al origen cuando este termina en un solo salto
  (medido en los contrastes). La byte-exactitud medida cubre
  LF sin BOM por la vía UI y, por API, CRLF y un BOM inicial
  como carácter U+FEFF; por la vía UI un BOM inicial lo retira
  `TextDecoder` antes de la vista previa, así que la afirmación
  byte a byte de la vista previa se acota a LF sin BOM.
- El límite de 256 KiB se aplica sobre los bytes UTF-8 ya
  decodificados; un archivo en otra codificación se rechaza en
  la vista previa sin escribir nada.
- Los enlaces «Nuevo» abren el editor real del proyecto
  propietario; la biblioteca no crea registros por esas vías.
- El veredicto numérico se lee junto a `element_slices`: las
  excepciones acotan su causa medida y la revisión
  independiente debe aceptarlas o rechazarlas.

## Ficheros de esta evidencia

- `receipt.json` — recibo completo (verificable con `--verify`).
- `reference-manifest.json` — 138 referencias únicas con SHA-256.
- `capability-traversal.txt` — salida del focal (1 passed, 79 parches).
- `library-{1440,1280,390}.png`, `importar-{1440,1280,390}.png` —
  capturas run2 del candidato.
