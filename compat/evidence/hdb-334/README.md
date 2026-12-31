# HDB-334 — Verificación transversal de accesibilidad y continuidad entre las vistas (R9-27)

Revisión transversal sobre la UI integrada, sin duplicar
implementación: esta tarea no construye superficie nueva ni añade
parches web (la serie sigue en 158 y el manifiesto del bundle se
verificó `all_match: true` en la base). Mide en fresco lo ya
entregado por las tareas propietarias de R9, ejercita en Chromium
real los recorridos de teclado de los 18 destinos y devuelve cada
desviación a su responsable con puntero y evidencia. Ningún FAIL se
convierte en PASS sin recomputar: los píxeles de los 63 casos son
medición fresca de esta corrida, y bordes/colores planos son
herencia declarada por caso (máximos persistidos por la tarea
propietaria, extraídos de su recibo; un valor ausente hace fallar el
caso en cerrado).

## Inventario reconciliado: 18 rutas, 21 estados

El título y el AC hablan de «18 vistas/rutas»; `Visual.csv` trae 63
filas R9-27 = 21 nombres × 3 tamaños. La reconciliación medida es:

- **18 rutas servidas** (orden del rail, el mismo de HDB-309 y del
  prototipo): `portfolio`, `library`, `mine`, `board`, `plan`,
  `feedback`, `drafts`, `docs`, `adr`, `agents`, `recipes`,
  `execution`, `review`, `sync`, `stats`, `archive`, `settings` y
  `guide`, servidas en `/`, `/projects/hod/library`,
  `/projects/hod/my-work`, `/projects/hod/board`,
  `/projects/hod/milestones`,
  `/projects/hod/board?needsFeedback=true`, `/projects/hod/drafts`,
  `/projects/hod/documentation`, `/projects/hod/decisions`,
  `/projects/hod/agents`, `/projects/hod/recipes`,
  `/projects/hod/execution`, `/projects/hod/review`,
  `/projects/hod/sync`, `/projects/hod/statistics`,
  `/projects/hod/archived`, `/projects/hod/settings` y
  `/projects/hod/guide`.
- **3 estados sobre el tablero**, no rutas: `detalle` (ficha de
  tarea abierta sobre `/board`, HDB-314), `buscar` (panel global de
  búsqueda sobre `/board`, HDB-310) y `flujo` (layout de flujo del
  tablero, HDB-318).

Por tanto esta evidencia afirma «18 rutas recorridas por teclado y
21 estados medidos visualmente», nunca «18 rutas» para la matriz de
21 nombres que no se sirve como tal.

## Método y condiciones de semilla

- **Región entregada** (convención de las tareas propietarias):
  recorte de contenido `x=[234,W)` en escritorio y `x=[0,W)` en
  móvil, `y=[0,H)` (rail R9-02 excluido). Presupuesto dentro de la
  región: píxeles con diferencia RGB máxima > 32 ≤ 1 % (recomputado
  en fresco contra `referencia/pantallas/*-{1440,1280,390}.png` del
  kit, verificadas por SHA contra `Visual.csv` y `SHA256SUMS`);
  bordes ≤ 4 px CSS (≤ 6 px en móvil) y colores planos ±5 RGB
  **heredados declarados** por caso desde el recibo de la tarea
  propietaria (campo `inherited_source` de cada caso).

  **Errata de `board-1280`:** este caso no sigue la convención de su
  propietaria. En HDB-311 se midió en la región heredada `y=[60,H)`
  con 7390 píxeles sobre 690360 (1,07 %, DIFERENCIA); en la
  recomputación fresca de R9-27 se midió en `y=[0,H)` con 6548
  píxeles sobre 753120 (0,869 %, PASS íntegro con bordes/planos
  heredados en tolerancia). Es recomputación fresca legítima
  —también bajan los píxeles, de 7390 a 6548, y no es un
  repintado—, pero el cambio de región por sí solo ya volcaría el
  veredicto: los píxeles heredados sobre la región fresca darían
  7390/753120 = 0,981 % ≤ 1 %. La frase «misma convención que las
  propietarias» no vale para este caso.
- **Corrida persistida**: run2 (63 PNG `estado-ancho.png` en esta
  carpeta). Run1 se midió para determinismo (Δ ≤ 0,05 % y mismo
  veredicto en los 63) y sus PNG no se persisten; el sha256 de cada
  candidato de ambas corridas quedó en el recibo
  (`candidate_sha256`).
- **Semilla de laboratorio**: copia desechable del workspace del
  kit construida solo con operaciones CLI admitidas, como en
  HDB-308..333. Alineaciones declaradas en `seed.conditions`:
  retirada de los 105 placeholders `R9-01 placeholder N` (solo en la
  copia), dependencias entre proyectos restauradas
  (HOD-101 → ND-101, HOD-102 → PK-101; efecto declarado: en
  `agents` el siguiente título pasa a ser HOD-103 frente al HOD-101
  sin alinear de HDB-324, y su medición fresca se sostiene tal
  cual) y propuesta pendiente de Ada sobre HOD-101 acuñada por CLI
  en la copia (condición de captura de `review` de HDB-328;
  sidecar byte-idéntico en run2).
- **Teclado real** en Chromium headless (Playwright): Tab hasta el
  control esencial de cada ruta sin tocar el puntero, Enter/Espacio/
  Escape/flechas según el destino, foco visible medido a nivel de
  estilo computado (`outline`/`box-shadow` del elemento enfocado;
  la pintura del anillo en píxeles es NOT_RUN, ver abajo). Árbol de
  accesibilidad de Chromium vía CDP por ruta como sustituto del
  lector real (NOT_RUN declarado).
- **320 px, paisaje y zoom 200 %**: `overflow_x` del documento y
  controles interactivos recortados (rect fuera del viewport CSS)
  por ruta en 320×640, paisaje 844×390 y zoom 200 % (640 px CSS ×
  factor de escala 2). Sin solapes ni destinos recortados:
  `overflow_x ≤ 1` y 0 recortados en las 18 rutas y los 3 tamaños.
- **Contraste de avisos**: ratio WCAG desde color/fondo computados
  (con subida por ancestros) sobre la barra de guía (15,86), el
  estado de Ajustes tras guardar copia (6,53; `role="status"`) y la
  píldora de simulación de Ejecuciones (5,88): los tres ≥ 4,5.

## Reproducir

```bash
CARGO_TARGET_DIR=/ruta/a/target-dedicado CARGO_BUILD_JOBS=2 \
  python3 scripts/build_once.py --repo . \
  --target x86_64-unknown-linux-gnu --receipt /ruta/build-once-receipt.json
HDB334_BUILD_ONCE=/ruta/build-once-receipt.json \
  python3 compat/runner/hdb334_receipt.py --binary /ruta/a/hodei-boards
python3 compat/runner/hdb334_receipt.py --verify compat/evidence/hdb-334/receipt.json
python3 compat/runner/hdb334_receipt.py --self-test
```

**Trazabilidad del binario.** El recibo cita el build-once real de
esta evidencia: revisión
`a37dfa9c0359c52e966e30aee425018996a6ea0c` (línea de versión
`hodei-boards 0.1.0 (revision a37dfa9c0359, profile release)`,
sha256 del artefacto
`54f4d0078b0af60fdc73dd4c6b1a82d1042382daaedb7d70a747f0d92d1721bd`,
recibo build-once sha256
`b88e11f2acba38045897c18b7ec444462a66b1bfa1b013dab272737de74b29c1`
con `artifact_matches: true`), persistido junto a esta evidencia en
[`build-once-receipt.json`](build-once-receipt.json). Navegador:
Chromium headless `160.0.8195.19` vía Playwright (registrado en el
recibo). Sin parches web nuevos en esta tarea: el bundle es el de
la base (158 parches, `all_match: true`).

## Veredictos (separados)

- **Integridad del arnés: PASS** — referencias del kit por SHA-256
  (138/138), semilla/CLI sin discordancias, determinismo run1/run2
  en los 63 casos, recorridos ejecutados sin errores de página,
  árbol de laboratorio sin escrituras en los recorridos puros de
  teclado (0 ficheros de registro cambiados) y aislamiento del
  usuario verificado por SHA antes/después.
- **Veredicto de producto: FAIL.** 38 de 63 casos visuales quedan
  dentro del presupuesto y 25 en DIFERENCIA (tabla abajo, con su
  tarea responsable); en accesibilidad, las 18 rutas pasan el
  recorrido de teclado y los controles negativos de recorte, pero
  dos controles de foco fallan (trampa del detalle y retorno de
  foco al cerrar buscar). Ninguna excepción convierte un FAIL en
  PASS: `execution` a 1280/390 reproduce en fresco los porcentajes
  honestos de HDB-329 (1,339 % / 3,426 %) sin repintarlos.

| Estado (responsable) | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| portfolio (HDB-313) | 2,493 % DIFERENCIA | 2,72 % DIFERENCIA | 4,634 % DIFERENCIA |
| library (HDB-321) | 0,493 % PASS | 0,37 % PASS | 0,526 % PASS |
| mine (HDB-324) | 0,153 % PASS | 0,221 % PASS | 0,159 % PASS |
| board (HDB-311) | 0,688 % PASS | 0,869 % PASS | 0,159 % PASS |
| plan (HDB-323) | 0,355 % PASS | 0,499 % PASS | 0,637 % PASS |
| feedback (HDB-319) | 0,014 % PASS | 0,02 % PASS | 0,045 % PASS |
| drafts (HDB-330) | 0,137 % PASS | 0,197 % PASS | 0,451 % PASS |
| docs (HDB-322) | 2,696 % DIFERENCIA | 2,838 % DIFERENCIA | 8,341 % DIFERENCIA |
| adr (HDB-326) | 1,86 % DIFERENCIA | 2,671 % DIFERENCIA | 4,649 % DIFERENCIA |
| agents (HDB-324) | 2,188 % DIFERENCIA | 2,137 % DIFERENCIA | 1,606 % DIFERENCIA |
| recipes (HDB-332) | 0,306 % PASS | 0,487 % PASS | 1,123 % DIFERENCIA |
| execution (HDB-329) | 0,908 % PASS | 1,339 % DIFERENCIA | 3,426 % DIFERENCIA |
| review (HDB-328) | 1,54 % DIFERENCIA | 2,142 % DIFERENCIA | 5,957 % DIFERENCIA |
| sync (HDB-316) | 0,351 % PASS | 0,506 % PASS | 1,147 % DIFERENCIA |
| stats (HDB-325) | 0,585 % PASS | 0,456 % PASS | 0,252 % PASS |
| archive (HDB-330) | 0,014 % PASS | 0,02 % PASS | 0,045 % PASS |
| settings (HDB-315) | 1,13 % DIFERENCIA | 1,205 % DIFERENCIA | 3,158 % DIFERENCIA |
| guide (HDB-333) | 0,074 % PASS | 0,107 % PASS | 0,045 % PASS |
| detalle (HDB-314) | 18,158 % DIFERENCIA | 6,492 % DIFERENCIA | 0,923 % DIFERENCIA |
| buscar (HDB-310) | 0,43 % PASS | 0,462 % PASS | 0,01 % PASS |
| flujo (HDB-318) | 0,217 % PASS | 0,195 % PASS | 0,205 % PASS |

Bordes heredados: todos dentro de tolerancia salvo `detalle`
(59 px / plano 32 de HDB-314, que ya fallaba bordes y planos en su
entrega; el píxel fresco en escritorio además refleja los cambios
posteriores de la ficha de HDB-328, no una regresión de esta
tarea). Planos heredados: 0 en todos los demás casos. Sin parches
nuevos: sanar estos porcentajes pertenece al contrato de cada
tarea responsable, no a esta revisión transversal.

## Accesibilidad por ruta (teclado real, sin puntero)

Foco visible: en las 18 rutas, las 15 primeras paradas de Tab
muestran `outline` sólido computado de 2–3 px (15/15 en cada ruta).
«320/200 %» resume 320 px, paisaje 844×390 y zoom 200 % sin
desborde ni recortes en esa ruta (PASS en las 18 × 3). El árbol de
accesibilidad (CDP) se registró por ruta en el recibo (`ax_tree`):
nodos/nombres/encabezados como sustituto del lector real.

| Ruta | Teclado (control esencial) | Foco visible | 320 px / paisaje / 200 % |
| --- | --- | --- | --- |
| portfolio | sí (26 Tab → Añadir proyecto) | sí (15/15) | PASS |
| library | sí (28 Tab → Importar Markdown) | sí (15/15) | PASS |
| mine | sí (36 Tab → tarjeta HOD-101) | sí (15/15) | PASS |
| board | sí (27 Tab → Nueva tarea) | sí (15/15) | PASS |
| plan | sí (28 Tab → Asignar tareas) | sí (15/15) | PASS |
| feedback | sí (27 Tab → Responder) | sí (15/15) | PASS |
| drafts | sí (28 Tab → Editar borrador) | sí (15/15) | PASS |
| docs | sí (33 Tab → Editar) | sí (15/15) | PASS |
| adr | sí (30 Tab → Nuevo) | sí (15/15) | PASS |
| agents | sí (29 Tab → pestaña Consola JSON) | sí (15/15) | PASS |
| recipes | sí (29 Tab → Previsualizar) | sí (15/15) | PASS |
| execution | sí (27 Tab → selector de tarea, flecha) | sí (15/15) | PASS |
| review | sí (29 Tab → pestaña Historial) | sí (15/15) | PASS |
| sync | sí (27 Tab → Revisar entrega) | sí (15/15) | PASS |
| stats | sí (27 Tab → tarjeta de estado) | sí (15/15) | PASS |
| archive | sí (27 Tab → Limpieza) | sí (15/15) | PASS |
| settings | sí (31 Tab → Diagnóstico local) | sí (15/15) | PASS |
| guide | sí (27 Tab → Empezar 01) | sí (15/15) | PASS |

Controles especiales medidos (detalle en `journeys.special`):

- **`detalle` abierto por teclado: FAIL de trampa.** La ficha se
  abre por Tab+Enter sobre la tarjeta HOD-101 (39 Tab), con foco
  dentro del panel `dialog[aria-modal]`; 29 de 30 Tab permanecen
  dentro, pero el Tab 30 sale a `BODY` y continúa por la página
  (secuencia `… studio-task-save → BODY → theme-toggle …` en
  `trap_keys`). Escape sí cierra y devuelve el foco al enlace
  abridor. Desviación devuelta a **HDB-314** (ficha de tarea).
- **`buscar` Ctrl+K: PASS acotado con un FAIL de retorno.** En
  este arnés Ctrl+K abre el panel (18 resultados), el foco entra
  al input, el vacío se anuncia en región `aria-live` («Sin
  resultados coincidentes») y Escape cierra; pero tras Escape el
  foco cae a `BODY` en vez de volver al botón Buscar. Desviación
  devuelta a **HDB-310**. La clase histórica «Ctrl+K no respondió»
  de HDB-316 sigue UNKNOWN: esta observación acotada no la cierra.
- **Alternativa a arrastre: PASS.** El disparador Mover por tarjeta
  (`task-move-trigger`) y el selector de Estado de la ficha
  (`studio-task-status`) se alcanzan por Tab sin puntero; ninguna
  acción esencial medida depende de color, hover o puntero.
- **Atrás: PASS.** Rail por teclado a Ajustes y «atrás» del
  navegador devuelve al tablero.
- **Panel móvil: PASS.** A 390×844, Menú se alcanza en 1 Tab, abre
  la navegación (16 destinos visibles) y Ajustes se activa por
  teclado.
- **Guía: PASS.** Empezar 01 por teclado navega al tablero, la
  barra se cierra con su botón alcanzado por Tab y el foco vuelve
  al botón Empezar (contrast de la barra: 15,86).
- **Anuncios: PASS medido.** Región `aria-live` en el vacío de
  búsqueda y `role="status"` en Ajustes tras guardar copia
  («Copia de preferencias guardada en este navegador.», contraste
  6,53); píldora de Ejecuciones 5,88. Sin errores de página en
  ningún recorrido.

## NOT_RUN declarados

- **Lector de pantalla real: NOT_RUN.** Navegador usado: Chromium
  headless `160.0.8195.19` (Playwright). Lector: Orca 51.2 está
  instalado (`/usr/bin/orca`, AT-SPI2 2.62.2), pero el arnés
  headless no dispone de canal de captura de voz de Orca sobre
  Chromium (sin Xvfb ni sumidero AT-SPI cableado), así que no se
  fingió cobertura de lector. Sustituto ejercitado: árbol de
  accesibilidad de Chromium por CDP por ruta (`ax_tree` del
  recibo) más inventario DOM de roles, nombres accesibles y
  regiones `aria-live`.
- **Subclaim AC2 «con lector real… registrar navegador y lector»:
  PARCIALMENTE SIN CUBRIR.** Lector real NOT_RUN con la causa
  anterior (Orca 51.2/AT-SPI2 instalado pero sin canal de captura
  de voz en el arnés headless; sustituto ejercitado árbol AX por
  CDP + inventario DOM/live, que no equivale a cobertura hablada)
  y, con el FAIL de producto en pie, ese subclaim no puede darse
  por cubierto.
- **Pintura en píxeles del anillo de foco: NOT_RUN.** El foco
  visible se midió a nivel de estilo computado en cada parada;
  no se segmentó el anillo pintado por control.
- **Clase histórica HDB-316 sobre Ctrl+K: sigue UNKNOWN** (ver el
  control de `buscar` arriba).

## Focales Rust

Con `-j2`: `guided-tours.txt` (4 pruebas en verde, re-ejecutado en
esta entrega; salida íntegra en esta carpeta). El focal
`capability_traversal` s24 «continuity» se **hereda declarado** de
HDB-333 (`compat/evidence/hdb-333/capability-traversal.txt`, en
verde a 158 parches): entre `d257a04a` (binario de HDB-333) y esta
base `a37dfa9c` no cambió `crates/` (solo arnés y evidencia de
HDB-333), y en el momento de esta entrega la máquina no reunía las
condiciones de disciplina para re-lanzarlo (memoria disponible por
debajo de 20 GiB con builds ajenos activos en curso, intocables),
así que no se re-ejecutó ni se afirmó como fresco. El arnés no
ejecutó `cargo test` del workspace.

## Desviaciones devueltas a su responsable

Visuales (porcentaje fresco sobre la región entregada; puntero al
README de la tarea propietaria en `compat/evidence/`): portfolio
3 tamaños (HDB-313); docs 3 (HDB-322); adr 3 (HDB-326); agents 3
(HDB-324, con la condición de semilla declarada); recipes 390
(HDB-332); execution 1280/390 (HDB-329, reproducidos sin repintar);
review 3 (HDB-328); sync 390 (HDB-316); settings 3 (HDB-315);
detalle 3 píxel + bordes heredados (HDB-314; el exceso en
escritorio refleja además los cambios de ficha de HDB-328).
Accesibilidad: trampa de foco de la ficha de tarea tras el último
control (HDB-314) y foco a `BODY` al cerrar la búsqueda con Escape
(HDB-310). La consola de HDB-331 (2,158/2,109/3,280 %) no es un
estado R9-27 y no se re-mide aquí; queda heredada de su entrega.


