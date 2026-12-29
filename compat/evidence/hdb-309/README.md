# Evidencia R9-02 — Marco Studio completo (HDB-309)

Veredicto de producto: **FAIL** (honesto). Integridad del arnés: **PASS**.
Tras la corrección del NO APTO (rebase sobre main, padding móvil a 10 px e
Inter embebida idéntica a la del prototipo), la banda de texto de navegación
queda resuelta (0,11–0,18 % de píxeles >32) y el tamaño 1440×900 cumple el
umbral AC5 en los tres estados (0,50–0,61 %). Persisten dos residuos con
causa aislada y registrada, declarados abajo como excepción AC5 para revisión
independiente: a 1280×720 el bloque paisaje+pie va 3 px desplazado respecto
al prototipo (total 1,47–1,86 %) y en móvil la caja de glifos del botón Menú
difiere un 19,40 % pese a fuente, estilos y tinta idénticos (su rect de
botón difiere y el hinting de los glifos cae en otra posición fraccionaria). Nada se
ha maquillado: el recibo separa integridad de veredicto y `--strict-product`
sale con código 1.

## Identidad reproducible

- Commit base de la evidencia: `806dea247c6e367f1ea19d740cdd60b79a54b1d1`
  (arnés con bandas/estilos/rects, sobre los arreglos `0018`/`0019` y el
  rebase limpio de la rama sobre main `3616ddb`, sin conflictos: main no
  había tocado el bundle web, el manifiesto ni el conteo de parches).
- Binario: `hodei-boards 0.1.0 (revision 806dea247c6e, profile release)`;
  SHA-256 `15886f4bb4cc79209f4055a5c987295e2bed0b5cb8f1828aa35bd31c513c98fb`
  (36716376 bytes). Recibo build-once: `NOT_FOUND` (no existe en este
  worktree; el binario se compiló con `cargo build --target
  x86_64-unknown-linux-gnu -j2` directo).
- Bundle: huella y hashes por fichero en `receipt.json` (`bundle`); el JS
  servido es `chunk-sv6qq5ky.js` y el CSS `chunk-t03whq8k.css`, reconstruidos
  desde los parches `0001..0019` del oráculo fijado (ver
  `crates/hodei-boards/assets/web/NOTICE.md`). El test
  `s24_studio_continuity_52_catalog_and_negative_controls` (conteo 19,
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
| board | 1280×720 | 1.4655 % | ≤4 px: máx. 3 | ≤5: máx. 0 | 0.1378 % | 5.9531 % | 5.3176 % | DIFERENCIA |
| board | 390×844 | 19.3966 % | ≤6 px: máx. 1 | ≤5: máx. 0 | — | — | — | DIFERENCIA |
| guide | 1440×900 | 0.6064 % | ≤4 px: máx. 1 | ≤5: máx. 0 | 0.1085 % | 2.2445 % | 2.3148 % | REQUIERE_REVISION |
| guide | 1280×720 | 1.8584 % | ≤4 px: máx. 3 | ≤5: máx. 0 | 0.1378 % | 5.9531 % | 8.5324 % | DIFERENCIA |
| guide | 390×844 | 19.3966 % | ≤6 px: máx. 1 | ≤5: máx. 0 | — | — | — | DIFERENCIA |
| portfolio | 1440×900 | 0.5266 % | ≤4 px: máx. 1 | ≤5: máx. 0 | 0.1412 % | 2.2445 % | 1.1905 % | REQUIERE_REVISION |
| portfolio | 1280×720 | 1.4969 % | ≤4 px: máx. 3 | ≤5: máx. 0 | 0.1792 % | 5.9531 % | 5.3176 % | DIFERENCIA |
| portfolio | 390×844 | 19.3966 % | ≤6 px: máx. 1 | ≤5: máx. 0 | — | — | — | DIFERENCIA |

Lectura: los bordes y los colores planos cumplen en los nueve casos. La
banda de texto quedó aislada y resuelta al embeber la Inter del prototipo:
antes de la corrección el total de escritorio era 3,5–5,0 % con los
píxeles-núcleo de navegación un 21 % por debajo de la referencia; ahora
`texto_nav` vale 0,11–0,18 % y 1440×900 cumple. El residuo vive en las
bandas `paisaje` y `pie` a 720 px de alto (hitos `sun_top` y
`footer_border` con delta +3 px; a 900 px el delta es −1 px) y en la caja
móvil (abajo). El diagnóstico en el mismo rasterizador
(`visual.same_rasterizer` en el recibo) sigue probando que el rail del kit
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
  desde su `@font-face` woff2 embebida; el candidato carga ahora la misma
  cara (mismo fichero vía parche `0019`, 49 084 bytes, SHA-256
  `547e2008…074fc`, declarado igual: sin rango de peso) más las dos Geist del
  resto de la aplicación. En ambos lados `document.fonts.check` confirma
  Inter a 13/19 px y pesos 550/650. Antes de `0019` el candidato no tenía
  ningún `@font-face` Inter y resolvía la fuente del sistema.
- Estilos computados de texto: idénticos en marca (19 px, interlineado
  28,12 px, letter-spacing −0,7 px), grupos (10 px, peso 650, 1,4 px),
  destinos (13 px, peso 550, interlineado 18,85 px) y botón Menú (13 px,
  peso 550) en ambos lados. Difieren solo los contenedores sin texto
  directo (`#rail`/`.studio-footer`: 14 px/20,72 px en el prototipo frente
  a 16 px/24 px en el candidato; sus hijos sobrescriben tamaño e
  interlineado).
- Rects DOM a 1440: rail, marca, grupo, destinos Cartera y Tareas y selector
  de actor coinciden hasta la fracción (p. ej. grupo en y=145,53125 en
  ambos). El contenedor del pie no: prototipo y=816,15625 h=83,84375 frente
  a candidato y=815 h=85 (delta de borde −1 px). A 720 el pie del prototipo
  va en y=632,15625 h=87,84375 frente a y=635 h=85 del candidato (+3 px de
  borde, misma y=678 del selector de actor): ese desplazamiento del bloque
  paisaje+pie a alto compacto es la causa aislada del exceso 1280.
- Móvil: la cabecera ya declara 10 px arriba en ambos lados (parche `0018`;
  el botón Menú del candidato queda en y=10, como el del prototipo), pero
  el rect del botón difiere (prototipo x=7,796875 w=85 con padding
  8/11 px; candidato x=12 w=77 con padding 0/8 px). La caja de glifos
  medida en imagen es ref x∈[22,79] y∈[23,33] frente a cand x∈[22,79]
  y∈[22,33] (delta máximo 1 px) y, sobre las capturas archivadas y la
  referencia del kit recortadas a esa caja unión, la tinta es idéntica
  (139 píxeles oscuros y 67 medios en ambos lados, misma suma de canales):
  con fuente, estilos y tinta iguales, el 19,40 % restante es cobertura
  antialiased desplazada por la distinta posición fraccionaria del
  contenido dentro del botón (ninguna traslación entera de ±3 px en x o
  ±2 px en y baja de 15 %). Queda como residuo declarado, no maquillado.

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
- Determinismo entre las dos corridas de captura idénticas salvo jitter de
  raster ±1 RGB en diagonales del paisaje (2 píxeles medidos en la corrida
  anterior; en esta, los porcentajes de run1 y run2 coinciden al detalle);
  el criterio exige mismo veredicto y Δ% < 0,01 (detalle en el recibo).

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
7. Pixel threshold vs immutable PNGs (residuo aislado): con la misma Inter embebida, estilos de texto idénticos y rects de marca/grupos/destinos/actor idénticos hasta la fracción a 1440, los totales son 0,50–0,61 % a 1440×900 (cumple), 1,47–1,86 % a 1280×720 (bandas paisaje 5,95 % y pie 5,32–8,53 %; hitos del bloque paisaje+pie +3 px a alto compacto, pie y=635 h=85 frente a y=632,15625 h=87,84375 del prototipo) y 19,40 % en la caja móvil (fuente/estilos/tinta idénticos; rect del botón x=12 w=77 frente a x=7,796875 w=85 del prototipo, cobertura subpíxel). Bordes ≤3 px y colores planos exactos en los nueve casos. Excepción raster declarada para revisión independiente (AC5), con la evidencia en `visual.font_isolation` y las bandas por caso.

## Cómo reproducir

```sh
# Kit externo (fuera del bundle) y binario release ya compilado:
unzip -o Hodei-Boards-Studio-R9.zip -d /tmp/muse-r9-<dir>   # o --kit <ruta>
python3 compat/runner/hdb309_receipt.py --self-test
python3 compat/runner/hdb309_receipt.py --kit /tmp/muse-r9-<dir>
python3 compat/runner/hdb309_receipt.py --verify compat/evidence/hdb-309/receipt.json
```

La corrida completa tarda unos minutos (semilla con el binario, dos pasadas
de captura 3×3, recorridos y comparación CLI). El recibo se autoprotege con
`receipt_sha256`; cualquier falsificación se detecta al verificar.

## Nota de disciplina de memoria y reconstrucciones

El bundle web se reconstruyó seis veces en total en esta tarea, siempre
tras medir en navegador y nunca en bucle ciego: (1) parche del marco,
(2) corrección de especificidad del padding compacto detectada en humo,
(3) correcciones de resaltado/pie/móvil, (4) igualación del raster de
texto, (5) padding móvil a 10 px (parche `0018`) y (6) Inter embebida del
prototipo (parche `0019`). Cada reconstrucción es
`scripts/rebuild_web_bundle.py --write-assets` (Bun, sin Cargo) y quedó
verificada contra el manifiesto. Cargo se ejecutó
siempre con `-j2` en serie y memoria disponible muy por encima del umbral.
