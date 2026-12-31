# HDB-339 — Trampa de foco de la ficha de tarea (Tab/Shift+Tab ciclan dentro del panel)

La ficha de detalle de tarea (`StudioTaskPanel`, entregada por
HDB-314) se anuncia `aria-modal="true"` pero no cicla el foco dentro
del panel: medido dos veces (arnés de HDB-334 y revisión en frío
independiente), con la ficha abierta por teclado 29 de 30 Tab quedan
dentro y el Tab 30 escapa desde `studio-task-save` a `BODY`,
continuando por la página tras el backdrop. Shift+Tab desde el
primer control escapaba igualmente, y tras la fuga el foco quedaba
en otro elemento intermedio, así que ni siquiera el Escape devolvía
con fiabilidad el foco al abridor (el Escape en captura de
`TaskDetails` solo llega si el foco está dentro del panel, y el
respaldo por ventana solo actúa con el foco caído a `BODY`).

## Corrección (parche web `0159`, propietario `StudioTaskPanel.tsx`)

Se reutiliza el patrón que ya emplea el drawer de Agentes
(HDB-327, parche `0132`), sin sistema de foco nuevo: un listener de
`keydown` en ventana que, ante Tab/Shift+Tab, enumera los
controlables del panel (`tabIndex >= 0`), lleva el foco del último
al primero en Tab y del primero al último en Shift+Tab, y contiene
también el foco caído fuera del panel. El contenedor del panel
(`tabIndex={-1}`, foco inicial cuando no hay autofocus de título)
cuenta como antes del primer control, así Shift+Tab desde el foco
inicial también cicla al último en vez de salir. Escape queda como
salida: lo captura `TaskDetails` dentro del panel
(`studioStashAndClose`) y `TaskPageLayer` devuelve el foco al
elemento que abrió la ficha al desmontar la hoja (mecanismo ya
existente, parche `0040`); la trampa garantiza que el foco nunca ha
escapado, así Escape siempre llega por esa vía.

Serie web: 159 parches (0159 nuevo, sin renumerar), bundle
reconstruido con `all_match: true`, NOTICE.md y el conteo de
`capability_traversal` (158 → 159) actualizados en el mismo commit
(`c0c8bd37`).

## Evidencia por teclado (secuencias exactas de HDB-334)

**PENDIENTE MEDIDO — sin ejecutar.** La verificación por teclado
exige el binario release con el bundle nuevo, y la disciplina de
memoria de esta tarea (insistencia del usuario, reiterada) manda pausar
todo build cargo con `MemAvailable < 20 GiB`. Entre las 04:23 y las
04:53 CET del 31-12-2026 la memoria disponible medida con `free -h`
osciló entre 13 y 19 GiB (una sola lectura de 20 GiB a las ~04:26,
antes de que el árbol estuviera en commit y sin builds ajenos en
ese instante); hubo builds `rustc`/`cargo` ajenos activos en varias
ventanas (intocables) y nunca se reunieron a la vez ≥20 GiB con el
árbol limpio. No se compiló ni se fingió la medida: las secuencias
Tab x30 (Tab 29 = `studio-task-save`, Tab 30 = retorno al primer
control, 30/30 dentro del panel, sin parada en `BODY`), Shift+Tab
desde el primer control (wrap a `studio-task-save`) y Escape con
foco devuelto al abridor sobre `document.activeElement` quedan
**pendientes de corrida** con el arnés ya versionado
`compat/runner/hdb339_receipt.py` (secuencias `tab_cycle` y
`shift_tab_cycle`, ver su docstring).

Lo sí medido sin build cargo en esta entrega:

- **Bundle:** reconstrucción desde el oráculo fijado con
  `scripts/rebuild_web_bundle.py --write-assets` →
  `all_match: true`, 159 parches, puerta de licencias OK
  (manifiesto en `crates/hodei-boards/assets/web/manifest.json`,
  parche 0159 sha256
  `3bc70b2b940ae8de4b44af911f9111595cf8a2a131fac60e67f1f12e58a91355`).
- **Arnés:** `--self-test` en verde (salida persistida en
  [`self-test.txt`](self-test.txt)): hashes (genuino verifica /
  forjado detectado), regiones, tolerancias, rechazo de
  `BODY`/tema/otra-tarjeta como abridor, comparador y delta de
  píxeles sintéticos (idéntico = 0, desplazamiento detectado),
  herencia HDB-314 de `detalle` presente (borde 59 px, plano 32) y
  baseline HDB-334 en los 3 tamaños.
- **Delta de assets (antes de píxeles):** CSS byte-idéntico a la
  base (502604 bytes, sha256 `75e5b37e83557615…`, el mismo de
  HDB-334), `index.html` y favicon idénticos; JS +690 bytes
  (7829692 → 7830382, solo el listener de Tab/Shift+Tab, sin
  cambios de render); NOTICE +352 bytes (la frase del conteo a
  159). El parche no toca CSS ni estructura renderizada.

## Delta visual en `detalle` (medido contra HDB-334)

**PENDIENTE MEDIDO a nivel de píxeles.** Sin binario no hay captura
fresca que comparar: los porcentajes de HDB-334 para `detalle`
(18,158 % a 1440x900, 6,492 % a 1280x720, 0,923 % a 390x844, todos
DIFERENCIA heredada de HDB-314 con bordes 59 px / plano 32) quedan
como baseline intacta y el arnés los delta-medira contra la
captura fresca (`visual.delta_vs_hdb334`) en cuanto haya build.
A nivel de assets el delta es el declarado arriba (CSS idéntico,
JS solo-foco): no se afirma un delta de píxeles de 0 sin medirlo,
y ningún FAIL heredado se ha convertido en PASS.

## Reproducir

```bash
CARGO_TARGET_DIR=/ruta/a/target-dedicado CARGO_BUILD_JOBS=2 \
  python3 scripts/build_once.py --repo . \
  --target x86_64-unknown-linux-gnu --receipt /ruta/build-once-receipt.json
HDB339_BUILD_ONCE=/ruta/build-once-receipt.json \
  python3 compat/runner/hdb339_receipt.py --binary /ruta/a/hodei-boards
python3 compat/runner/hdb339_receipt.py --verify compat/evidence/hdb-339/receipt.json
python3 compat/runner/hdb339_receipt.py --self-test
```

El bundle web se reconstruye con
`scripts/rebuild_web_bundle.py --oracle <checkout> --write-assets
--out-manifest crates/hodei-boards/assets/web/manifest.json`
(serie de 159 parches, `all_match: true`).

**Trazabilidad del binario.** PENDIENTE MEDIDO: no hay build-once
en esta entrega (sin build cargo por la disciplina de memoria de
arriba; no se declara ningún SHA de artefacto y el recibo del
arnés registrará `NOT_FOUND` con fallo de integridad si se lanza
sin `HDB339_BUILD_ONCE`, como en HDB-334). El binario de HDB-334
(sha256 `54f4d0078b0af60f…`, revisión `a37dfa9c0359`) lleva el
bundle de 158 parches sin la trampa y no sirve para verificar
esta corrección.

## Focales Rust

**PENDIENTES MEDIDOS — sin ejecutar.** El focal
`capability_traversal` (s24 «continuity», conteo ya actualizado a
159 en el commit `c0c8bd37` junto al bundle) no se ha lanzado:
exige build cargo y la memoria disponible no reunió ≥20 GiB con
el árbol limpio en esta sesión (ver arriba). No se afirma verde
sin corrida; su salida persistida
(`capability-traversal.txt`) la generará la corrida de cierre
abajo.

## Cierre pendiente (cuando `MemAvailable` ≥ 20 GiB)

Con el árbol limpio, `free -h` ≥ 20 GiB y a lo sumo un build
ajeno (`pgrep -a rustc` antes; nunca más de 2 builds):

```bash
CARGO_TARGET_DIR=/ruta/a/target-dedicado CARGO_BUILD_JOBS=2 \
  python3 scripts/build_once.py --repo . \
  --target x86_64-unknown-linux-gnu --receipt /ruta/build-once-receipt.json
cp /ruta/a/target-dedicado/x86_64-unknown-linux-gnu/release/hodei-boards /ruta/temporal-propio/hodei-boards
CARGO_TARGET_DIR=/ruta/a/target-dedicado CARGO_BUILD_JOBS=2 \
  cargo test -j2 -p hodei-boards --test capability_traversal \
  s24_studio_continuity_52_catalog_and_negative_controls \
  2>&1 | tee compat/evidence/hdb-339/capability-traversal.txt
HDB339_BUILD_ONCE=/ruta/build-once-receipt.json \
  python3 compat/runner/hdb339_receipt.py --binary /ruta/temporal-propio/hodei-boards \
  --kit /tmp/muse-r9-85Tbsb --workdir /ruta/disco-de-trabajo/run-work
python3 compat/runner/hdb339_receipt.py --verify compat/evidence/hdb-339/receipt.json
python3 compat/runner/hdb339_receipt.py --self-test
```

Eso produce `receipt.json` (con los tres comportamientos de
teclado en `journeys.tab_cycle` / `journeys.shift_tab_cycle`, el
delta visual contra HDB-334 en `visual.delta_vs_hdb334`),
`build-once-receipt.json` persistido con SHA de artefacto,
`reference-manifest.json`, `detalle-{1440,1280,390}.png` de la
corrida persistida y `capability-traversal.txt`; esta sección y
los veredictos se rellenan entonces con esas medidas, sin tocar
producto ni bundle.

## NOT_RUN declarados

- **Lector de pantalla real: NOT_RUN.** Sin canal de captura de voz
  en el arnés headless (Orca instalado pero no conducible sobre
  Chromium headless con captura programática, misma causa que
  HDB-334). Sustituto ejercitado: árbol de accesibilidad de
  Chromium por CDP sobre la ficha abierta (`ax_tree_open_sheet` del
  recibo) e inventario DOM.
- **Pintura en píxeles del anillo de foco: NOT_RUN.** El foco
  visible se midió a nivel de estilo computado
  (`outlineStyle`/`outlineWidth`/`boxShadow` de
  `document.activeElement`) en cada parada; no se segmentó el
  anillo pintado por control.
- **Navegador real fuera de Chromium: NOT_RUN.** Solo Chromium
  headless vía Playwright.
- **Revisión independiente en frío de esta entrega: NOT_RUN.**
  Este recibo es la primera evidencia de HDB-339; la revisión que
  detectó el defecto en HDB-334 no se ha re-ejecutado sobre el
  parche 0159.
- **Builds cargo de verificación (build-once, focal
  `capability_traversal`, arnés de teclado/visual): PENDIENTES
  MEDIDOS.** Causa: disciplina de memoria de la tarea
  (`MemAvailable` ≥ 20 GiB antes de cada build); en esta sesión
  la memoria disponible osciló entre 13 y 19 GiB con builds
  ajenos activos en varias ventanas, sin ventana válida con el
  árbol limpio. Sustituto en esta entrega: bundle reconstruido
  por la vía bun (`all_match: true`) y `--self-test` del arnés
  en verde; la corrida de cierre está escrita arriba con sus
  comandos exactos.

## Veredictos (separados)

- **Corrección + bundle: medido.** Parche 0159 en el propietario
  (`StudioTaskPanel.tsx`, patrón HDB-327), bundle reconstruido
  `all_match: true` a 159 parches con licencias OK, NOTICE y
  conteo de `capability_traversal` a 159 en el mismo commit
  (`c0c8bd37`), CSS byte-idéntico a la base y JS +690 bytes
  solo-foco. `--self-test` del arnés en verde
  ([`self-test.txt`](self-test.txt)).
- **Verificación por teclado, focal `capability_traversal`,
  build-once y delta visual en píxeles: PENDIENTES MEDIDOS.**
  Sin build cargo por disciplina de memoria (ver arriba); el
  arnés y los comandos de cierre quedan versionados para
  ejecutarlos en cuanto `MemAvailable` ≥ 20 GiB. Ningún
  comportamiento se da por verde sin corrida y ningún FAIL
  heredado (visual de `detalle`, HDB-314) se ha tocado.
- **Integridad del arnés (lo ejecutado): PASS.** Referencias del
  bundle por SHA en la reconstrucción y negativos del
  `--self-test` (hash forjado, comparador y delta sintéticos,
  abridor falso) detectados; sin escrituras fuera de esta
  carpeta y del scratch propio ya retirado.
