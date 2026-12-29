# Evidencia R9-02 — Marco Studio completo (HDB-309)

Veredicto de producto: **PASS**. Integridad del arnés: **PASS**.
Tras la segunda corrección del NO APTO (rebase sobre main `ff2029d` sin
conflictos, parche `0020` de igualación exacta móvil/pie y huella Inter
calculada desde el CSS servido), los nueve casos cumplen el umbral AC5
(≤1 % de píxeles con diferencia RGB máxima >32; máximo 0,61 % a 1440×900,
0,13 % a 1280×720 y 0,0 % en la caja móvil). No queda ninguna excepción de
píxeles: el botón Menú móvil tiene ahora el rect exacto del prototipo
(`x=7,796875 y=10 w=85 h=36,84375`, antes `x=12 w=77`) y el pie a 720 px
también (antes `y=635 h=85`; ahora `y=632,15625 h=87,84375`, idéntico al
prototipo). El único delta residual es el contenedor del pie a 1440×900
(−1,16 px de borde, dentro de la tolerancia ≤4 px), sin efecto en el
veredicto. `--strict-product` sale con código 0.

## Identidad reproducible

- Commit base de la evidencia: `706ab5a9247e` (parche `0020` más bundle
  reconstruido y arnés con huella Inter calculada, sobre el rebase limpio
  de la rama sobre main `ff2029d`: main no tocó el bundle web, el
  manifiesto ni el conteo de parches, y el rebase cerró sin conflictos en
  los 13 commits).
- Binario: `hodei-boards 0.1.0 (revision 706ab5a9247e, profile release)`;
  SHA-256 `001e10ef43168c44a8f01cb8a7479d5d227a85f6c2c785ee54d42d312747bf1c`
  (37298008 bytes). Recibo build-once: `NOT_FOUND` (no existe en este
  worktree; el binario se compiló con `cargo build --release --target
  x86_64-unknown-linux-gnu -j2` directo y se copió a una ruta propia
  antes de la corrida, porque el directorio target es compartido).
- Bundle: huella y hashes por fichero en `receipt.json` (`bundle`); el JS
  servido es `chunk-sv6qq5ky.js` (7470309 bytes, SHA-256
  `ab552da3…e188d`) y el CSS `chunk-t03whq8k.css` (431735 bytes, SHA-256
  `9be6e1f2…101f4e`), reconstruidos desde los parches `0001..0020` del
  oráculo fijado (ver `crates/hodei-boards/assets/web/NOTICE.md`). El test
  `s24_studio_continuity_52_catalog_and_negative_controls` (conteo 20,
  byte-identical) pasa.
- Kit de referencia externo verificado por hash contra `matrices/Visual.csv`
  y `SHA256SUMS`: 138 referencias comprobadas,
  138 únicas, 179
  entradas en `SHA256SUMS`, sin ausentes ni alterados. Manifiesto adjunto:
  `reference-manifest.json`.
- Entorno fijo de captura: Chromium 160.0.8195.19,
  flags `--disable-gpu --disable-lcd-text`, locale `es-ES`, zona
  `Europe/Madrid`, esquema claro, hora fija `2026-12-29T12:00:00Z`.
  La semilla se construyó solo en un directorio temporal borrado tras la
  corrida; el backlog del usuario y el árbol (fuera de esta evidencia) no
  cambian (aislamiento en el recibo).

## Regiones entregadas y tolerancias (AC4/AC5)

Solo se compara el marco y el lateral; los contenidos de pantalla son de las
tareas R9 posteriores y no se puntúan.

- Escritorio (1440×900 y 1280×720): recorte del rail `x∈[0,234)`, alto
  completo. Bordes ≤4 px CSS, colores planos ±5 RGB, ≤1 % de píxeles con
  diferencia RGB máxima >32.
- Móvil (390×844): caja de glifos del botón Menú en la cabecera cerrada
  (único elemento del marco visible en ese estado; el resto de la cabecera
  es R9-03). Bordes ≤6 px, colores ±5, ≤1 % en esa caja. El cajón abierto
  se adjunta como evidencia de recorrido (`captures/run1/drawer-390.png`).

Bandas (las calcula el comparador en cada caso, `visual.run1[].bands` en el
recibo): `texto_nav` = filas `[0, sun_top)`, `paisaje` = `[sun_top,
footer_border)`, `pie` = `[footer_border, alto)`, sobre el recorte del rail;
`sun_top` y `footer_border` son los hitos medidos en la imagen de referencia.

| Estado | Tamaño | Píxeles >32 | Bordes | Color plano | texto_nav | paisaje | pie | Caso |
|---|---|---|---|---|---|---|---|---|
| board | 1440×900 | 0.5014 % | ≤4 px: máx. 1 | ≤5: máx. 0 | 0.1085 % | 2.2445 % | 1.1905 % | REQUIERE_REVISION |
| board | 1280×720 | 0.0944 % | ≤4 px: máx. 0 | ≤5: máx. 0 | 0.1244 % | 0.0000 % | 0.0000 % | REQUIERE_REVISION |
| board | 390×844 | 0.0000 % | ≤6 px: máx. 0 | ≤5: máx. 0 | — | — | — | REQUIERE_REVISION |
| guide | 1440×900 | 0.6064 % | ≤4 px: máx. 1 | ≤5: máx. 0 | 0.1085 % | 2.2445 % | 2.3148 % | REQUIERE_REVISION |
| guide | 1280×720 | 0.0944 % | ≤4 px: máx. 0 | ≤5: máx. 0 | 0.1244 % | 0.0000 % | 0.0000 % | REQUIERE_REVISION |
| guide | 390×844 | 0.0000 % | ≤6 px: máx. 0 | ≤5: máx. 0 | — | — | — | REQUIERE_REVISION |
| portfolio | 1440×900 | 0.5266 % | ≤4 px: máx. 1 | ≤5: máx. 0 | 0.1412 % | 2.2445 % | 1.1905 % | REQUIERE_REVISION |
| portfolio | 1280×720 | 0.1258 % | ≤4 px: máx. 0 | ≤5: máx. 0 | 0.1659 % | 0.0000 % | 0.0000 % | REQUIERE_REVISION |
| portfolio | 390×844 | 0.0000 % | ≤6 px: máx. 0 | ≤5: máx. 0 | — | — | — | REQUIERE_REVISION |

Lectura: los nueve casos cumplen AC5 (bordes, colores planos y ≤1 %
de píxeles). El parche `0020` cerró los dos residuos de la corrección
anterior: a 1280×720 el bloque paisaje+pie ya no va desplazado (bandas
`paisaje` y `pie` al 0,0 %; total 1,47–1,86 % → 0,09–0,13 %) y la caja
móvil baja del 19,40 % al 0,0 % al igualar el rect del botón. A 1440×900
los totales no cambian (0,50–0,61 %): el pie conserva el `padding-block:
6px` porque 900 px cae en la banda 780–910 del prototipo, y la banda
`texto_nav` sigue en 0,11–0,14 % tras embeber la Inter (`0019`). El
diagnóstico en el mismo rasterizador (`visual.same_rasterizer` en el
recibo) sigue probando que el rail del kit
es píxel-idéntico a un render local del HTML del prototipo en este Chromium
(`kit_vs_local_rail_pct` = 0,0 en ambos estados).

DOM del marco en la captura del tablero a 1440 px: orden de destinos
exacto (Cartera, Biblioteca, Mi trabajo, selector, Tareas, Planificación,
Preguntas, Borradores, Documentos, Decisiones, Agentes, Recetas y relevos,
Ejecuciones, Revisiones, Sincronización, Estadísticas, Archivo, Ajustes y
Recorridos en el pie), contadores Cartera 3, Mi trabajo 5, Tareas 10,
Preguntas 1 y Borradores 1, selector «Hodei Boards · HOD» y actor por
defecto Ilargia (primer asignado de la semilla) con avatar «IL».

## Aislamiento de fuente/estilos/rects (prototipo frente a candidato)

Registrado por el arnés en `visual.font_isolation` (estilos computados,
FontFaceSet y rects DOM de ambos lados; candidato en
`visual.styles_run1`/`visual.dom_run1`, prototipo en
`visual.same_rasterizer.prototype_dom`):

- Fuente resuelta: el prototipo carga una única cara `Inter` peso `normal`
  desde su `@font-face` woff2 embebida; el candidato carga la misma cara
  (mismo fichero vía parche `0019`, 49 084 bytes) más las dos Geist del
  resto de la aplicación. El SHA-256 ya no es una constante declarada: el
  arnés lo calcula desde el DATA URI del CSS servido (activo embebido
  probado byte-idéntico a la ruta servida por el manifiesto) y desde el
  DATA URI del HTML del prototipo; ambos dan
  `547e20084dd8c790810ed9d511253308763e1843eaf701fcb2119e6f317074fc`
  (`inter_matches_prototype: true` en el recibo). En ambos lados
  `document.fonts.check` confirma Inter a 13/19 px y pesos 550/650.
- Estilos computados de texto: idénticos en marca (19 px, interlineado
  28,12 px, letter-spacing −0,7 px), grupos (10 px, peso 650, 1,4 px) y
  destinos (13 px, peso 550, interlineado 18,85 px) en ambos lados, según
  `visual.styles_run1` frente a `visual.same_rasterizer.prototype_dom`.
  Difieren solo los contenedores sin texto directo (`#rail`/`.studio-footer`:
  14 px/20,72 px en el prototipo frente a 16 px/24 px en el candidato; sus
  hijos sobrescriben tamaño e interlineado).
- Rects DOM a 1440: marca, grupo, destinos Cartera y Tareas y selector de
  actor coinciden hasta la fracción en ambos lados (grupo en
  y=145,53125; Cartera `x=12 y=51 w=210 h=27,84375`; Tareas `y=217,328125`;
  actor `x=46 y=858 w=176 h=36`). El contenedor del pie no: prototipo
  y=816,15625 h=83,84375 frente a candidato y=815 h=85 (delta de borde
  −1,16 px, dentro de la tolerancia ≤4 px; es el `edge_max` 1 de los casos
  1440). A 720 el pie ya coincide hasta la fracción: prototipo y=632,15625
  h=87,84375 y candidato y=632,15625 h=87,84375 (antes el candidato iba en
  y=635 h=85 por congelar el `padding-block: 6px` del ítem en 640–1000; el
  parche `0020` lo mueve a la banda 780–910 del prototipo con base 8 px).
- Móvil: con el parche `0020` el candidato declara lo mismo que el
  prototipo en los valores que el recibo registra: cabecera con
  `padding-left` 7,8 px (2vw a 390) y 10 px arriba en ambos lados, y botón
  Menú con `padding` 8/11 px e interlineado 18,85 px (1,45 × 13 px) en
  ambos lados. El rect del botón es idéntico hasta la fracción: prototipo
  y candidato `x=7,796875 y=10 w=85 h=36,84375` (antes el candidato iba en
  x=12 w=77 con padding 0/8 px y altura fija `h-9`). La caja de glifos
  medida en imagen y la comparación sobre ella dan 0,0 % de píxeles >32.

## Recorridos (AC2/AC3), todos con teclado real

| Recorrido | Resultado |
|---|---|
| Menú completo por Tab a 720 px de alto (18 destinos en orden, selector entre Mi trabajo y Tareas, actor al final, foco visible de 3 px, paisaje nunca enfocado) | PASS |
| Último destino (Ajustes) alcanzable a 720 px sin solapar paisaje ni pie | PASS |
| Selector de proyecto sin ratón (Tab + flecha: HOD→PK, recarga conserva ámbito) | PASS |
| Cambiar actor sin ratón (Ilargia→Ane: avatar, contador Mi trabajo y persistencia tras recargar) | PASS |
| Volver (atrás del navegador y activación de Documentos con Enter + vuelta) | PASS / PASS |
| Menú móvil (Tab al botón Menú, Enter abre, Escape cierra y devuelve el foco) | PASS |
| Los 18 destinos abren pantalla real o vista declarada con su tarea R9 | PASS |
| Rutas antiguas en servicio moniproyecto (/, /board, /tasks, /milestones, /documentation, /decisions, /statistics, /settings, /archived, /my-work, /drafts) | PASS |
| Reversión clásica (preferencia Studio off restaura el lateral clásico y el toggle vuelve) | PASS |
| Lector de pantalla real | NOT_RUN (sin lector en este entorno; la evidencia de foco/árbol es automática, no un pase de SR) |

SVG decorativo: el paisaje lleva `aria-hidden=true`, `focusable=false`, sin
controles dentro y `pointer-events:none`; el recorrido con Tab nunca lo
enfoca y no aparece como destino. Destinos declarados (abren ruta real que
nombra a su tarea, sin simular la pantalla): Biblioteca (R9-12), Agentes
(R9-18), Revisiones (R9-20), Recetas y relevos (R9-21), Ejecuciones (R9-22),
Sincronización (R9-23) y Recorridos (R9-26).

## Negativos (sin falsos éxitos)

De la corrida completa (registrados en `seguridad_regresion` del recibo):

- Recibo falsificado (veredicto cambiado sin rehacer el hash): detectado.
- Referencia sustituida (un byte alterado en copia del kit): detectado por hash.
- Orden de destinos intercambiado: detectado por comparador.
- CLI contra semilla tras reiniciar el binario: 16 tareas comparadas, 0 desajustes.
- Determinismo entre las dos corridas de captura idénticas (mismo veredicto y
  mismos porcentajes al detalle en esta corrida; el criterio exige mismo
  veredicto y Δ% < 0,01, detalle en el recibo).

Solo en `--self-test` (no forma parte de la corrida completa):

- Deriva de región sintética (barra desplazada 10 px): detectada
  (8 comprobaciones del self-test en PASS).

## Excepciones declaradas (revisión independiente)

1. Revisiones count chip absent: no proposals API in the client yet (list endpoint arrives with R9-20); destination opens its declared view.
2. Desktop topbar (breadcrumb, search field, undo/redo, theme icon) is R9-03 scope and outside the delivered rail region; Ctrl+K search remains available in the frame.
3. Mobile closed topbar beyond the Menú button (Demo pill, search button, undo/redo/theme/settings icons) is R9-03 scope; delivered mobile region is the Menú glyph box plus the drawer journey.
4. Screen contents (board, portfolio, guide bodies) are owned by R9-04/R9-06/R9-26 and are not compared; only frame/rail pixels are delivered here.
5. Real screen-reader run NOT_RUN (no SR in environment); keyboard/focus/ARIA-tree evidence is automated via Playwright.
6. Single-project serving: project selector shows the single project disabled and Cartera count is 1 (no workspace file); reference counts assume workspace serving.
7. Sin excepción de píxeles en esta corrida: los nueve casos cumplen AC5
   (≤1 %) con fuente Inter idéntica calculada desde el CSS servido,
   rects de marca/grupos/destinos/actor idénticos hasta la fracción a
   1440 y rect del botón móvil y del pie a 720 idénticos al prototipo.
   Queda solo el delta de borde del contenedor del pie a 1440×900
   (candidato y=815 h=85 frente a prototipo y=816,15625 h=83,84375;
   −1,16 px, dentro de la tolerancia ≤4 px), sin efecto en el veredicto.
   La cláusula condicional de excepción raster que el arnés adjunta al
   recibo no se dispara: no hay ningún caso por encima del 1 %.

## Cómo reproducir

```sh
# Kit externo (fuera del bundle) y binario release ya compilado:
unzip -o Hodei-Boards-Studio-R9.zip -d /tmp/muse-r9-<dir>   # o --kit <ruta>
python3 compat/runner/hdb309_receipt.py --self-test
python3 compat/runner/hdb309_receipt.py --kit /tmp/muse-r9-<dir> --strict-product
python3 compat/runner/hdb309_receipt.py --verify compat/evidence/hdb-309/receipt.json
```

La corrida completa tarda unos minutos (semilla con el binario, dos pasadas
de captura 3×3, recorridos y comparación CLI). El recibo se autoprotege con
`receipt_sha256`; cualquier falsificación se detecta al verificar.

## Nota de disciplina de memoria y reconstrucciones

El bundle web se reconstruyó siete veces en total en esta tarea, siempre
tras medir en navegador y nunca en bucle ciego: (1) parche del marco,
(2) corrección de especificidad del padding compacto detectada en humo,
(3) correcciones de resaltado/pie/móvil, (4) igualación del raster de
texto, (5) padding móvil a 10 px (parche `0018`), (6) Inter embebida del
prototipo (parche `0019`) y (7) igualación exacta móvil/pie (parche
`0020`), previa al rebase limpio sobre main `ff2029d`. Cada reconstrucción es
`scripts/rebuild_web_bundle.py --write-assets` (Bun, sin Cargo) y quedó
verificada contra el manifiesto. Cargo se ejecutó
siempre con `-j2` en serie y memoria disponible muy por encima del umbral.
