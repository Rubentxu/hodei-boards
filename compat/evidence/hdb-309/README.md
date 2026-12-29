# Evidencia R9-02 — Marco Studio completo (HDB-309)

Veredicto de producto: **FAIL** (honesto). Integridad del arnés: **PASS**.
El marco entrega marca, barra azul noche, selector, los 18 destinos en orden,
sol, montañas y pie con actor; todos los recorridos de teclado, selector,
actor, vuelta, menú móvil, rutas antiguas y destinos declarados pasan.
Las regiones entregadas cumplen bordes y colores planos en los nueve casos,
pero el umbral de píxeles (≤1 % con diferencia RGB máxima >32) no se alcanza
(3,5–5,0 % en escritorio; 46,3 % en la pequeña caja del botón Menú móvil).
La excepción de rasterización de texto está declarada abajo con su causa
medida y queda para revisión independiente, como exige AC5. Nada se ha
maquillado: el recibo separa integridad de veredicto y `--strict-product`
sale con código 1.

## Identidad reproducible

- Commit base de la evidencia: `0728e4c80231b5372c6897b8d3b41786998fb946`.
- Binario: `hodei-boards 0.1.0 (revision 0728e4c80231, profile release)`; SHA-256
  `966e67684a70eb12cb45ed5c31dd167ce4d85e25863db4eb91f345ac9aee3791` (36572376 bytes).
  Recibo build-once: `NOT_FOUND` (no existe en este
  worktree; el binario se compiló con `cargo build -j2` directo).
- Bundle: huella y hashes por fichero en `receipt.json` (`bundle`); el JS
  servido es `chunk-sv6qq5ky.js` y el CSS `chunk-t03whq8k.css`, reconstruidos
  desde los parches `0001..0017` del oráculo fijado (ver
  `crates/hodei-boards/assets/web/NOTICE.md`).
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

| Estado | Tamaño | Píxeles >32 | Bordes | Color plano | Caso |
|---|---|---|---|---|---|
| board | 1440×900 | 3.4948 % | ≤4 px: máx. 1 | ≤5: máx. 0 | DIFERENCIA |
| board | 1280×720 | 4.6569 % | ≤4 px: máx. 3 | ≤5: máx. 0 | DIFERENCIA |
| board | 390×844 | 46.2865 % | ≤6 px: máx. 2 | ≤5: máx. 0 | DIFERENCIA |
| guide | 1440×900 | 3.604 % | ≤4 px: máx. 1 | ≤5: máx. 0 | DIFERENCIA |
| guide | 1280×720 | 5.0445 % | ≤4 px: máx. 3 | ≤5: máx. 0 | DIFERENCIA |
| guide | 390×844 | 46.2865 % | ≤6 px: máx. 2 | ≤5: máx. 0 | DIFERENCIA |
| portfolio | 1440×900 | 3.5005 % | ≤4 px: máx. 1 | ≤5: máx. 0 | DIFERENCIA |
| portfolio | 1280×720 | 4.6641 % | ≤4 px: máx. 3 | ≤5: máx. 0 | DIFERENCIA |
| portfolio | 390×844 | 46.2865 % | ≤6 px: máx. 2 | ≤5: máx. 0 | DIFERENCIA |

Lectura: bordes y colores planos cumplen en los nueve casos. El exceso de
píxeles se concentra en los bordes antialiased de los glifos de texto (las
zonas de iconos y paisaje quedan por debajo del 1 % por banda). El
diagnóstico en el mismo rasterizador (`visual.same_rasterizer` en el recibo)
prueba que el rail del kit es píxel-idéntico a un render local del HTML del
prototipo en este Chromium (`kit_vs_local_rail_pct` = 0,0) y que los rects
DOM del candidato coinciden con el prototipo hasta la fracción; aun así, la
cobertura antialiased de los glifos difiere entre el DOM del candidato
(React/Tailwind) y el del prototipo en el mismo navegador. Es la excepción
de rasterización declarada para revisión independiente.

DOM del marco en la captura del tablero a 1440 px: orden de destinos
exacto (Cartera, Biblioteca, Mi trabajo, selector, Tareas, Planificación,
Preguntas, Borradores, Documentos, Decisiones, Agentes, Recetas y relevos,
Ejecuciones, Revisiones, Sincronización, Estadísticas, Archivo, Ajustes y
Recorridos en el pie), contadores Cartera 3, Mi trabajo 5, Tareas 10,
Preguntas 1 y Borradores 1, selector «Hodei Boards · HOD» y actor por
defecto Ilargia (primer asignado de la semilla) con avatar «IL».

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

- Recibo falsificado (veredicto cambiado sin rehacer el hash): detectado.
- Referencia sustituida (un byte alterado en copia del kit): detectado por hash.
- Orden de destinos intercambiado: detectado por comparador.
- Deriva de región sintética (barra desplazada 10 px): detectada.
- CLI contra semilla tras reiniciar el binario: 16 tareas comparadas, 0 desajustes.
- Determinismo entre las dos corridas de captura idénticas salvo jitter de
  raster ±1 RGB en diagonales del paisaje (2 píxeles medidos); el criterio
  exige mismo veredicto y Δ% < 0,01 (detalle en el recibo).

## Excepciones declaradas (revisión independiente)

1. Revisiones count chip absent: no proposals API in the client yet (list endpoint arrives with R9-20); destination opens its declared view.
2. Desktop topbar (breadcrumb, search field, undo/redo, theme icon) is R9-03 scope and outside the delivered rail region; Ctrl+K search remains available in the frame.
3. Mobile closed topbar beyond the Menú button (Demo pill, search button, undo/redo/theme/settings icons) is R9-03 scope; delivered mobile region is the Menú glyph box plus the drawer journey.
4. Screen contents (board, portfolio, guide bodies) are owned by R9-04/R9-06/R9-26 and are not compared; only frame/rail pixels are delivered here.
5. Real screen-reader run NOT_RUN (no SR in environment); keyboard/focus/ARIA-tree evidence is automated via Playwright.
6. Single-project serving: project selector shows the single project disabled and Cartera count is 1 (no workspace file); reference counts assume workspace serving.
7. Pixel threshold vs immutable PNGs: the kit rail PNGs are pixel-identical to a local render of the Studio prototype HTML in this Chromium (visual.same_rasterizer kit_vs_local_rail_pct), and candidate DOM rects match the prototype to the fraction, yet glyph-edge antialiasing coverage still differs between the candidate (React/Tailwind ancestors, grayscale AA after --disable-lcd-text, font-smoothing/features aligned) and the prototype DOM in the same browser, leaving 3.5-5.0% of rail pixels above the >32 threshold while edges stay <=3px and flat colors are exact. Declared rasterization exception for independent review (AC5).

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

El bundle web se reconstruyó cuatro veces en total en esta tarea, siempre
tras medir en navegador y nunca en bucle ciego: (1) parche del marco,
(2) corrección de especificidad del padding compacto detectada en humo,
(3) correcciones de resaltado/pie/móvil, (4) igualación del raster de
texto. Cada reconstrucción es `scripts/rebuild_web_bundle.py --write-assets`
(Bun, sin Cargo) y quedó verificada contra el manifiesto. Cargo se ejecutó
siempre con `-j2` en serie y memoria disponible muy por encima del umbral.
