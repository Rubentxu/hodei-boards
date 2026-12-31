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
(integridad del arnés PASS, `--verify` en verde, abajo).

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

## Delta visual en `detalle` (medido contra HDB-334)

**EJECUTADO — delta medido, DIFERENCIA heredada intacta.** Capturas
frescas de `detalle` a los 3 tamaños en la corrida (`detalle-{1440,
1280,390}.png` persistidas) comparadas píxel a píxel contra el run2
de HDB-334 en la misma región (`visual.delta_vs_hdb334` del recibo):
1440x900 fresco 18,155 % frente a 18,158 % de HDB-334 (Δ 0,003 pp;
1252 px sobre el umbral 32 en la región), 1280x720 6,489 % frente a
6,492 % (Δ 0,003 pp; 1252 px), 390x844 0,915 % frente a 0,923 %
(Δ 0,008 pp; 1252 px). El veredicto fresco es DIFERENCIA en los tres
tamaños, igual que la baseline heredada de HDB-314 (bordes 59 px /
plano 32): ningún FAIL heredado se ha convertido en PASS, y el delta
de píxeles es el medido arriba, no un 0 afirmado. Confirma a nivel de
captura lo declarado a nivel de assets (CSS byte-idéntico, JS
solo-foco): sin regresión visual atribuible al parche 0159.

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

**Trazabilidad del binario.** EJECUTADO: build-once persistido en
[`build-once-receipt.json`](build-once-receipt.json) —
`HDB279-PASS`, artefacto sha256
`d9caa2a6a00c6b65d48ba2111a6c9b09296b3dc4e11b86fc7d18023cfd02743e`
(38280664 bytes), fuente `341937e42f58274688667ce5d97b9a3c41ac70b2`
(árbol limpio, `dirty: false`), perfil release, glibc requerida
2.39. El recibo del arnés registra el mismo SHA con
`artifact_matches: true` (nada de `NOT_FOUND`) y `--verify` confirma
`build-once-receipt.json: sha_match=True`. La copia corrida por el
arnés es byte-idéntica al artefacto (mismo sha256 tras copiar a
temporal propio fuera del repo).

## Focales Rust

**EJECUTADO — PASS 9/9.** `cargo test -j2 -p hodei-boards
--test capability_traversal` en verde (9 passed, 0 failed; incluye
`s24_studio_continuity_52_catalog_and_negative_controls` con el
conteo a 159 asertado). Salida persistida en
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
comportamientos de teclado en `journeys.tab_cycle` /
`journeys.shift_tab_cycle`, delta visual en
`visual.delta_vs_hdb334`), `build-once-receipt.json` con SHA de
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
- **Revisión independiente en frío de esta entrega: NOT_RUN.**
  Este recibo es la primera evidencia de HDB-339; la revisión que
  detectó el defecto en HDB-334 no se ha re-ejecutado sobre el
  parche 0159.
- **Builds cargo de verificación (build-once, focal
  `capability_traversal`, arnés de teclado/visual): EJECUTADOS.**
  Ver «Cierre ejecutado» (puertas ≥20 GiB medidas antes de cada
  paso). Quedan fuera, como hasta ahora: `cargo test` del
  workspace completo (solo el focal `-j2`).

## Veredictos (separados)

- **Corrección + bundle: medido.** Parche 0159 en el propietario
  (`StudioTaskPanel.tsx`, patrón HDB-327), bundle reconstruido
  `all_match: true` a 159 parches con licencias OK, NOTICE y
  conteo de `capability_traversal` a 159 en el mismo commit
  (`c0c8bd37`), CSS byte-idéntico a la base y JS +690 bytes
  solo-foco. `--self-test` del arnés en verde
  ([`self-test.txt`](self-test.txt)).
- **Verificación por teclado, focal, build-once y delta visual:
  EJECUTADO.** Teclado PASS (Tab 30/30 dentro con wrap en el Tab 30,
  Shift+Tab con wrap en ambos sentidos, Escape al abridor sobre
  `document.activeElement`); focal `capability_traversal` PASS 9/9;
  build-once PASS con artefacto `d9caa2a6…` desde fuente limpia
  `341937e4`; `--verify` y `--self-test` en verde. Delta visual en
  píxeles medido (Δ ≤0,008 pp por tamaño frente a HDB-334) con el
  veredicto heredado DIFERENCIA intacto en los tres tamaños: ningún
  FAIL heredado convertido en PASS.
- **Integridad del arnés (lo ejecutado): PASS.** Referencias del
  bundle por SHA en la reconstrucción y negativos del
  `--self-test` (hash forjado, comparador y delta sintéticos,
  abridor falso) detectados; sin escrituras fuera de esta
  carpeta y del scratch propio ya retirado.
