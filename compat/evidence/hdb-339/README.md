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

## Corrección del diálogo anidado (parche web `0160`)

La revisión independiente en frío de esta entrega (dictamen APTO CON
SALVEDADES) reprodujo los claims de 0159 y encontró una salvedad
nueva: abriendo la ficha por teclado y pulsando Enter en
`studio-task-archive` (Tab 27) se abre `task-archive-dialog`
(`aria-modal`, fuera del subárbol del panel) con el foco en su
contenedor, y el primer Tab expulsaba el foco a
`studio-task-close` —la rama «fuera del panel → primero/último» de
0159 actuando sobre un modal anidado—; en Tab×4 + Shift+Tab×2 el
foco alternaba panel y diálogo y Cancelar no aparecía. Escape sí
cerraba solo el diálogo devolviendo el foco a Archivar (correcto; no
se tocó).

Corrección mínima (parche `0160`, commit `555d13db`): en el mismo
handler de Tab de `StudioTaskPanel`, salir **sin `preventDefault`**
cuando otro `[role="dialog"][aria-modal="true"]` distinto del panel
está abierto o tiene el foco, dejando que la trampa propia del
`Modal` (captura en documento) ciclicle el diálogo anidado. Sin
modal anidado el comportamiento de 0159 no cambia (re-verificado
abajo: Tab 30/30, Shift+Tab y Escape→abridor). Serie web: 160
parches (0160 nuevo, sin renumerar), bundle reconstruido con
`all_match: true`, NOTICE.md y el conteo de `capability_traversal`
(159 → 160) en el mismo commit que el parche.

## Evidencia por teclado (secuencias exactas de HDB-334)

**EJECUTADO — PASS (corrida de cierre).** Secuencias exactas de
HDB-334 sobre el binario build-once de esta entrega (abajo), con las
puertas de memoria `free -h` ≥20 GiB registradas antes de cada build
o corrida pesada (detalle en «Cierre ejecutado»): `tab_cycle` **PASS**
— Tab 29 = `studio-task-save`, Tab 30 = `studio-task-close` (el
primer control: wrap, `tab30_wraps_to_first: true`), 30/30 paradas
dentro del panel y ninguna en `BODY` (`no_body_stop: true`); Escape
inmediato tras el Tab 30 cierra el panel y `document.activeElement`
crudo es el abridor (`tag A`, `aria-label` «Open HOD-101: …»).
`shift_tab_cycle` **PASS** — Shift+Tab desde el foco inicial del
panel envuelve a `studio-task-save`; Shift+Tab desde el primer
control envuelve al último y las paradas siguientes quedan dentro
(`shift_tab_from_first_wraps_to_last: true`); Tab tras el último
vuelve al primero y Escape devuelve el foco al mismo abridor.
Medidas parada a parada en `journeys.tab_cycle` /
`journeys.shift_tab_cycle` de [`receipt.json`](receipt.json)
(integridad del arnés PASS, `--verify` en verde, abajo). Las dos
secuencias originales se re-ejecutaron sobre el binario 0160 de esta corrección
con el mismo resultado PASS (Tab 30/30 con wrap en el Tab 30 a
`studio-task-close`, Shift+Tab con wrap en ambos sentidos, Escape al
abridor en ambas).

**Secuencia nueva `nested_dialog_cycle` — PASS (parada a parada).**
Apertura por teclado, Tab hasta `studio-task-archive` en el Tab 27
(`archive_button_focused_before_enter`: botón «Archivar», crudo de
`document.activeElement`), Enter abre `task-archive-dialog` con el
foco en su contenedor (`archiveDialogIsActive: true`,
`inArchiveDialog: true`, `inPanel: false`). Tab×4: `Close modal`
(×) → `task-archive-cancel` (Cancelar alcanzable por Tab en el Tab 2)
→ `task-archive-confirm` → `Close modal` (wrap del `Modal`).
Shift+Tab×2: `task-archive-confirm` → `task-archive-cancel`. Las
6 paradas dentro del diálogo (`all_stops_inside_dialog: true`, sin
ninguna en `studio-task-close`). Escape: cierra solo el diálogo
(`escape_closed_dialog: true`), la ficha sigue abierta
(`panel_still_open: true`) y el foco vuelve a `studio-task-archive`
(`focus_returned_to_archive: true` sobre el crudo). Medida en
`journeys.nested_dialog_cycle` del mismo recibo.

Medido además al margen de la corrida por teclado (bundle, arnés y assets):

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
- **Bundle 0160:** reconstrucción desde el oráculo fijado →
  `all_match: true`, 160 parches (parche 0160 sha256
  `131a46025a206a21e400bfa7329f3ee03a61ac5971aa794cff85c11b3f614cde`).
  Delta de assets frente a 0159: CSS byte-idéntico (mismo sha256
  `75e5b37e83557615…`), `index.html` y favicon idénticos; JS +182
  bytes (7830382 → 7830564, solo la salida temprana del handler);
  NOTICE +430 bytes (la frase del conteo a 160).

## Delta visual en `detalle` (medido contra HDB-334)

**EJECUTADO — delta medido, DIFERENCIA heredada intacta.** Capturas
frescas de `detalle` a los 3 tamaños en la corrida 0160
(`detalle-{1440,1280,390}.png` persistidas) comparadas píxel a píxel
contra el run2 de HDB-334 en la misma región
(`visual.delta_vs_hdb334` del recibo): 1440x900 fresco 18,162 %
frente a 18,158 % de HDB-334 (Δ 0,004 pp; 1532 px sobre el umbral 32
en la región), 1280x720 6,498 % frente a 6,492 % (Δ 0,006 pp; 1532
px), 390x844 0,937 % frente a 0,923 % (Δ 0,014 pp; 1532 px). El
veredicto fresco es DIFERENCIA en los tres tamaños, igual que la
baseline heredada de HDB-314 (bordes 59 px / plano 32): ningún FAIL
heredado se ha convertido en PASS, y el delta de píxeles es el
medido arriba, no un 0 afirmado. Contra las capturas persistidas de
`ed9bb072` (0159), medidas píxel a píxel en la misma región:
1376 px sobre el umbral 32 por tamaño y Δ de porcentaje fresco de
0,007 / 0,009 / 0,022 pp —el mismo orden que la variación entre
corridas ya medida (1252 px frente a HDB-334 en la corrida 0159)—;
el 0160 no toca render (CSS byte-idéntico, JS solo la salida
temprana del handler). Confirma a nivel de captura lo declarado a
nivel de assets: sin regresión visual atribuible a los parches.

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
(serie de 160 parches, `all_match: true`).

**Trazabilidad del binario.** EJECUTADO: build-once persistido en
[`build-once-receipt.json`](build-once-receipt.json) —
`HDB279-PASS`, artefacto sha256
`e386ca8a2c456bbb03df84f939126299c5d44645b5ad2dd2783fc20df5177457`
(38284760 bytes), fuente `555d13db6d2c2752c3fc509b4f5312b437a2d1a1`
(el commit del parche 0160; árbol limpio, `dirty: false`), perfil
release, glibc requerida 2.39. El recibo del arnés registra el mismo SHA con
`artifact_matches: true` (nada de `NOT_FOUND`) y `--verify` confirma
`build-once-receipt.json: sha_match=True`. La copia corrida por el
arnés es byte-idéntica al artefacto (mismo sha256 tras copiar a
temporal propio fuera del repo).

## Focales Rust

**EJECUTADO — PASS 9/9.** `cargo test -j2 -p hodei-boards
--test capability_traversal` en verde (9 passed, 0 failed; incluye
`s24_studio_continuity_52_catalog_and_negative_controls` con el
conteo a 160 asertado). Salida persistida en
[`capability-traversal.txt`](capability-traversal.txt). Nada de
`cargo test` del workspace: solo este focal.

## Cierre ejecutado (puertas de memoria y secuencia real)

En esta sesión de cierre (31-12-2026, CET) la puerta se midió con
`free -h` antes de cada build o corrida pesada, con `pgrep -a rustc`
para no contar builds ajenos (intocables; nunca más de 2 builds en
la máquina): arranque en 17-18 GiB; vigilancia cada 2-3 min entre
13 y 19 GiB (con `rustc` ajenos intermitentes) hasta abrir a las
05:27:53 con 20 GiB y 0 `rustc`. El primer `build_once` falló
(`build-failed` sin recibo; `/tmp` estaba al 100 % —3,4 MiB libres—
y se fijó `TMPDIR` en el disco de trabajo para el reintento). Nueva
vigilancia (19→14 GiB) hasta reabrir a las 05:44:46 con 30 GiB y
0 `rustc`. Con esa ventana: build release `-j2` OK (3m 52s),
`build_once` PASS con el SHA de arriba, focal 9/9 (puerta 28-29 GiB),
arnés con la copia del binario (puerta 28 GiB; una primera llamada
falló por `SameFileError` al apuntar `HDB339_BUILD_ONCE` al propio
destino —error operativo, corregido apuntando a una copia en
scratch—) y `--verify`/`--self-test` en verde (puerta 26-27 GiB).
El primer `--verify` tras la corrida válida reveló un defecto del
arnés (no del parche 0159): el digest se calculaba sobre claves
enteras en memoria (`baseline_334`), que al releer el JSON como
cadenas ordenan distinto y el auto-hash no verificaba. Corrección
mínima del arnés (round-trip JSON antes del digest, en el mismo
commit de evidencia) y re-corrida completa: `--verify` PASS
(auto-hash, manifiesto 138/138, PNG y build-once con SHA coincidente;
salida en [`verify.txt`](verify.txt)). Sin tocar producto ni bundle
0159. El scratch (target, copia del binario, workdirs) vivió fuera
del repo en el disco de trabajo porque `/tmp` estaba lleno; el kit
R9 se leyó de su ruta habitual ya extraída. Sin servidores propios
residuales (comprobado por cwd; los ajenos no se tocaron).

Corrección 0160 (misma sesión): puerta `free -h` antes de cada paso,
siempre ≥20 GiB —arranque 25 GiB; self-test del arnés 27 GiB;
rebuild del bundle 26 GiB (con un `rustc` ajeno de `editor-model`
intacto); build-once 26 GiB y 0 `rustc`; focal 27 GiB y 0 `rustc`;
arnés completo 28 GiB; `--verify`/`--self-test` 26 GiB—. Todo el
scratch (target cargo dedicado, `TMPDIR`, copia del binario y
workdir del arnés) vivió en disco grande fuera del repo en
`/var/mnt/DiscoAgentic/hdb339-0160-scratch/`; la copia corrida es
byte-idéntica al artefacto `e386ca8a…`. Secuencia real: parche 0160
generado desde el árbol a 0159 y bundle reconstruido
(`all_match: true`, 160) → commit `555d13db` → build-once PASS →
focal 9/9 → arnés (`tab_cycle`, `shift_tab_cycle` y
`nested_dialog_cycle` PASS, integridad PASS) → `--verify` y
`--self-test` en verde persistidos. Sin servidores propios
residuales (comprobado por cwd: solo quedan los ajenos de
hdb322/324/326/329, intactos).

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

Eso produce esta evidencia persistida: `receipt.json` (tres
secuencias de teclado en `journeys.tab_cycle` /
`journeys.shift_tab_cycle` / `journeys.nested_dialog_cycle`, delta
visual en `visual.delta_vs_hdb334`), `build-once-receipt.json` con SHA de
artefacto, `reference-manifest.json`, `detalle-{1440,1280,390}.png`,
`capability-traversal.txt`, `verify.txt` y `self-test.txt`.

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
- **Revisión independiente en frío del parche 0160: NOT_RUN.** La
  revisión en frío sí se re-ejecutó sobre 0159 y detectó la salvedad
  del diálogo anidado que el parche 0160 corrige (medida aquí con la
  secuencia exacta de su sonda); una re-revisión independiente del
  propio 0160 no se ha ejecutado.
- **Builds cargo de verificación (build-once, focal
  `capability_traversal`, arnés de teclado/visual): EJECUTADOS.**
  Ver «Cierre ejecutado» (puertas ≥20 GiB medidas antes de cada
  paso). Quedan fuera, como hasta ahora: `cargo test` del
  workspace completo (solo el focal `-j2`).

## Veredictos (separados)

- **Corrección + bundle: medido.** Parche 0159 en el propietario
  (`StudioTaskPanel.tsx`, patrón HDB-327), corregido por el parche
  0160 para el diálogo modal anidado (salida sin `preventDefault`
  cuando otro `aria-modal` está abierto o tiene el foco); bundle
  reconstruido `all_match: true` a 160 parches con licencias OK,
  NOTICE y conteo de `capability_traversal` a 160 en el mismo commit
  que cada parche (`c0c8bd37` y `555d13db`), CSS byte-idéntico a la
  base y JS solo-foco (+690 bytes en 0159, +182 en 0160).
  `--self-test` del arnés en verde
  ([`self-test.txt`](self-test.txt)).
- **Verificación por teclado, focal, build-once y delta visual:
  EJECUTADO.** Teclado PASS en las tres secuencias (Tab 30/30 dentro
  con wrap en el Tab 30, Shift+Tab con wrap en ambos sentidos,
  Escape al abridor sobre `document.activeElement`, y el diálogo
  anidado: Tab×4 + Shift+Tab×2 dentro de `task-archive-dialog` con
  Cancelar por Tab en el Tab 2 y Escape→`studio-task-archive` con la
  ficha abierta); focal `capability_traversal` PASS 9/9 a 160;
  build-once PASS con artefacto `e386ca8a…` desde fuente limpia
  `555d13db`; `--verify` y `--self-test` en verde. Delta visual en
  píxeles medido frente a HDB-334 (Δ ≤0,014 pp por tamaño) y frente
  a las capturas de `ed9bb072` (1376 px sobre umbral por tamaño) con
  el veredicto heredado DIFERENCIA intacto en los tres tamaños:
  ningún FAIL heredado convertido en PASS.
- **Integridad del arnés (lo ejecutado): PASS.** Referencias del
  bundle por SHA en la reconstrucción y negativos del
  `--self-test` (hash forjado, comparador y delta sintéticos,
  abridor falso) detectados; sin escrituras fuera de esta
  carpeta y del scratch propio ya retirado.
