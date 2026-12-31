# HDB-342 — Retirar el velo duplicado `bg-black/25` del overlay de la ficha en marco Studio

La ficha de tarea en marco Studio componía **doble velo** sobre el
tablero: el fill correcto `.studio-task-backdrop-fill`
`rgba(17,27,55,.34)` (parche `0031` de HDB-314, como el
`#panel::backdrop` del prototipo) **más** la capa
`bg-black/25 dark:bg-black/60` del envoltorio `TaskPageLayer`
(parche `0038` de HDB-310), que no se suprimía al pasar a `fixed`
para el marco Studio. Medido en HDB-341: la franja de tablero
visible tras la ficha (226 px a 1440, 66 px a 1280) difería en el
~95,4 % / ~96,5 % de sus píxeles frente a la referencia en los seis
estados de ficha a escritorio, mientras la hoja de cada ficha ya
medía ≤1 % salvo `relaciones-1440` (1,048 %, dato, clase C residual).

## Corrección (parche web `0162`, propietario `Layout.tsx`)

Corrección mínima acotada al dictamen de HDB-341, sin generalizar:
suprimir `bg-black/25 dark:bg-black/60` **solo cuando `coverFrame`**
(`studioFrame && presentation === 'panel'`), reutilizando la
condición ya existente en `TaskPageLayer`:

```tsx
const coverFrame = studioFrame && presentation === 'panel';
// With coverFrame the Studio sheet already paints its own backdrop fill
// (.studio-task-backdrop-fill, rgba(17,27,55,.34) like the prototype's
// #panel::backdrop); keeping bg-black/25 on this layer composed a double
// veil over the board strip visible beside the sheet. The classic panel
// presentation has no such fill, so it keeps bg-black/25 as its only veil.
return <div className={`${coverFrame ? 'fixed' : 'absolute'} inset-0 isolate ${coverFrame ? '' : presentation === 'panel' ? 'bg-black/25 dark:bg-black/60' : 'bg-surface'}`}>{children}</div>;
```

La presentación panel clásica usa esa capa como **único velo**:
retirarla globalmente la dejaría sin velo (regresión). Con la
condición, la clásica conserva `bg-black/25 dark:bg-black/60`
intacta (verificado abajo) y solo `coverFrame` deja de componerla.

Serie web: 162 parches (`0162` nuevo, sin renumerar), bundle
reconstruido con `all_match: true`, `NOTICE.md` y el conteo de
`capability_traversal` (161 → 162) actualizados en el mismo commit
que el parche (`eeeb7f48`). Delta de assets frente a 0161: JS
7830667 → 7830680 bytes (sha256 `9cc75dbb…`), CSS byte-idéntico
(502604 bytes, `75e5b37e…`), `index.html` y favicon idénticos.

## Remedida de los 12 casos desktop (fresco contra el kit)

Región entregada x=[234,W), píxeles con dif. RGB máx. >32 ≤1 %;
hoja x=[W−980,W). «Antes» = porcentaje persistido en HDB-341
(recibo, solo lectura); «después» = esta corrida sobre el binario
build-once de 0162.

| Caso | Región antes → después (%) | Hoja antes → después (%) | Franja después (%) |
| --- | --- | --- | --- |
| conversacion-1440 | 18,011 → 0,176 | 0,164 → 0,163 | 0,235 |
| ejecucion-1440 | 18,011 → 0,176 | 0,164 → 0,163 | 0,235 |
| expediente-1440 | 18,110 → 0,279 | 0,286 → 0,290 | 0,235 |
| responder-1440 | 18,601 → 0,155 | 0,160 → 0,182 | 0,039 |
| detalle-1440 | 18,160 → 0,326 | 0,348 → 0,347 | 0,235 |
| relaciones-1440 | 18,730 → 0,895 | 1,048 → 1,048 | 0,235 |
| conversacion-1280 | 6,280 → 0,202 | 0,205 → 0,203 | 0,177 |
| ejecucion-1280 | 6,280 → 0,202 | 0,205 → 0,203 | 0,177 |
| expediente-1280 | 6,424 → 0,350 | 0,358 → 0,362 | 0,177 |
| responder-1280 | 6,409 → 0,223 | 0,200 → 0,228 | 0,162 |
| detalle-1280 | 6,496 → 0,417 | 0,435 → 0,434 | 0,177 |
| relaciones-1280 | 6,461 → 0,383 | 0,398 → 0,397 | 0,177 |

Los 12 casos quedan en región ≤1 % y hoja ≤1 % **salvo el residual
declarado `relaciones-1440`**: hoja 1,048 % (idéntico al medido en
HDB-341), región 0,895 %. Ese caso **sigue DIFERENCIA** por píxeles
heredados de dato (filas de subtareas/documentos frente a la demo,
EXC-318-2/3, clase C de HDB-341): el parche no toca datos, no lo
repinta ni lo «arregla». La franja pasa del ~95,4 %/~96,5 %/~98,6 %
de HDB-341 a 0,039–0,235 %.

**Sonda de composición (un solo velo = píxel de franja igual al de
la referencia):** en los 12 casos desktop la sonda DOM a (300,300)
registra el envoltorio `TaskPageLayer` como
`fixed inset-0 isolate` con fondo computado `rgba(0,0,0,0)` (sin
`bg-black/25`) y el fill como `rgba(17,27,55,0.34)`. El píxel
(260,300) de la franja en el PNG candidato iguala al de la
referencia del kit con Δ máx. 0 a 1440 y Δ máx. 1 a 1280 (Δ de la
media de la franja ≤0,45 RGB), dentro de la tolerancia de raster:
un solo velo, no dos. Antes/después persistidos para `detalle` a
1440 y 1280: `antes-detalle-{1440,1280}.png` (copias byte-idénticas
de las capturas de HDB-341, sha256 registrados en el recibo) y
`detalle-{1440,1280}.png` frescas de esta corrida; las seis fichas
completas a los 3 tamaños están en esta carpeta.

## A 390: sin cambio material (medido)

La ficha ocupa todo el ancho (sin franja visible), por eso el
defecto no se veía a 390. Delta de región frente al porcentaje de
HDB-341: conversacion −0,002, ejecucion −0,003, expediente +0,009,
responder +0,059, detalle −0,002, relaciones −0,002 puntos
porcentuales (máx. 0,059 ≤ criterio 0,1 pp declarado en el recibo).
El delta píxel a píxel contra los PNG de HDB-341 es 0,377–0,521 %
de la región: el mismo orden que el suelo de ruido entre corridas
ya medido en HDB-339 (~1376 px ≈ 0,43 % a 390 incluso sin cambio de
render), así que se registra como ruido de raster y no como cambio
material; el porcentaje de región, que es el presupuesto, no se
mueve más de 0,059 pp en ningún estado.

## Presentación panel clásica: sin regresión

Sonda con el marco Studio apagado
(`localStorage hodei.studioNavigation=false`, superficie clásica,
`/projects/hod/board?task=HOD-101`): el envoltorio `TaskPageLayer`
conserva su capa única — clase
`absolute inset-0 isolate bg-black/25 dark:bg-black/60`, fondo
computado `oklab(0 0 0 / 0.25)`, posición `absolute` — y no existe
`.studio-task-backdrop-fill` en la clásica. Captura persistida:
`classic-detalle-1440.png`. Retirar la capa globalmente habría
dejado esta superficie sin velo; la condición `coverFrame` lo evita.

## Teclado/foco de la ficha (HDB-339 intacto)

Secuencias exactas de HDB-339 re-ejecutadas sobre este binario
(`hdb339_receipt.keyboard_journeys` verbatim, teclado real):

- `tab_cycle` **PASS**: Tab 29 = `studio-task-save`, Tab 30 =
  `studio-task-close` (wrap al primero), 30/30 paradas dentro del
  panel y ninguna en `BODY`; Escape tras el Tab 30 cierra la ficha
  y `document.activeElement` crudo es el abridor
  (`tag A`, aria «Open HOD-101: …»).
- `shift_tab_cycle` **PASS**: Shift+Tab desde el foco inicial y
  desde el primer control envuelven dentro del panel; Escape
  devuelve el foco al abridor.
- `nested_dialog_cycle` **PASS**: Tab hasta `studio-task-archive`,
  Enter abre `task-archive-dialog`; Tab×4 (`Close modal` →
  `task-archive-cancel` → `task-archive-confirm` → `Close modal`) y
  Shift+Tab×2 quedan dentro del diálogo (Cancelar alcanzable por
  Tab, sin ninguna parada en `studio-task-close`); Escape cierra
  solo el diálogo, la ficha sigue abierta y el foco vuelve a
  `studio-task-archive`.

El cambio es solo de clase condicional en el envoltorio; ni la
trampa de foco de `StudioTaskPanel` (0159/0160) ni el retorno de
`TaskPageLayer` (0040) se tocaron, y las tres secuencias lo
confirman parada a parada en `journeys` del recibo.

## Verificación ejecutada

- **Build-once PASS** con SHA persistido (no `NOT_FOUND`):
  [`build-once-receipt.json`](build-once-receipt.json), artefacto
  sha256 `c191670a…` (38284760 bytes), fuente limpia `f84e7479`
  (arnés + parche 0162; `dirty: false`), perfil release. Copia en
  disco grande `/var/mnt/DiscoAgentic/hdb342-bin/hodei-boards`
  (mismo sha256). Builds propios con `RUSTC_WRAPPER=` vacío y
  `CARGO_BUILD_JOBS=2` solo en esta corrida (nota de infraestructura
  `sccache` declarada en el objetivo; no es un fallo de código).
- **Focal `capability_traversal` PASS 9/9 a 162**, salida en
  [`capability-traversal.txt`](capability-traversal.txt). Nada de
  `cargo test` del workspace: solo el focal `-j2`.
- **Arnés**: `--verify` PASS con re-derivación de píxeles desde los
  PNG persistidos frente al kit (18 casos, región y hoja;
  salida en [`verify.txt`](verify.txt)) y `--self-test` en verde
  ([`self-test.txt`](self-test.txt)): auto-hash, forjado detectado,
  composición doble/velo único, lista de fallos repintada y
  porcentaje manipulado detectados.
- **Bundle**: `all_match: true` a 162 parches en el commit del
  parche (`eeeb7f48`), con `NOTICE.md` y conteo a 162.
- **Puertas de memoria**: `MemAvailable` ≥20 GiB antes de cada
  paso (rebuild 72 GiB; build-once 71 GiB con ventana de 0 `rustc`
  ajenos tras vigilancia; focal 70 GiB y 0 `rustc`; arnés
  69/62/58 GiB). Ajenos intactos; sin servidores propios residuales
  (comprobado por cwd: solo quedan los ajenos de hdb322/324/326/329).
- **Correcciones del arnés durante la evidencia** (solo
  `compat/runner/hdb342_receipt.py`, sin tocar producto ni el
  binario ya construido): llaves de cierre de las sondas JS, orden
  del `seed_cli` (comparar contra la semilla prístina antes de las
  alineaciones, como en 341), lectura de la clave real `taskLayer`
  de la sonda en `composition_ok` y criterio a 390 sobre la deriva
  del porcentaje de región frente a HDB-341 con el suelo de ruido
  de HDB-339 declarado. Ningún porcentaje se repintó: las tres
  corridas del arnés están reflejadas en el recibo final por su
  sonda/re-derivación, no por ajuste de umbrales de píxel.

## Reproducir

```bash
free -h   # MemAvailable debe ser >= 20 GiB antes de cada corrida
TMPDIR=/ruta/disco-grande CARGO_TARGET_DIR=/ruta/target-dedicado \
CARGO_BUILD_JOBS=2 RUSTC_WRAPPER= \
  python3 scripts/build_once.py --repo . \
  --expect-sha <fuente-limpia> --target x86_64-unknown-linux-gnu \
  --receipt compat/evidence/hdb-342/build-once-receipt.json
TMPDIR=/ruta/disco-grande CARGO_TARGET_DIR=/ruta/target-dedicado \
CARGO_BUILD_JOBS=2 RUSTC_WRAPPER= \
  cargo test -j2 -p hodei-boards --test capability_traversal
HDB342_BUILD_ONCE=$PWD/compat/evidence/hdb-342/build-once-receipt.json \
  python3 compat/runner/hdb342_receipt.py \
  --binary /ruta/copia/hodei-boards --strict-product
python3 compat/runner/hdb342_receipt.py --verify compat/evidence/hdb-342/receipt.json
python3 compat/runner/hdb342_receipt.py --self-test
```

## NOT_RUN declarados

- **Lector de pantalla real: NOT_RUN.** Sin canal de captura de voz
  en el arnés headless (Orca presente, no conducido; misma causa
  que HDB-334/339/340). Sustituto: árbol AX de Chromium por CDP
  sobre la ficha abierta (`ax_tree_open_sheet` de `tab_cycle`) e
  inventario DOM de roles/nombres.
- **Pintura en píxeles del anillo de foco: NOT_RUN.** Medido a
  nivel de estilo computado por parada; los píxeles del anillo no
  se segmentan por control.
- **Navegador real fuera de Chromium: NOT_RUN.** Solo Chromium
  headless vía Playwright ejercitado.
- **Revisión independiente en frío del parche 0162: NOT_RUN.** El
  alcance lo fijó el dictamen goldfish de HDB-341; una re-revisión
  independiente del propio 0162 no se ha ejecutado.
- **`cargo test` del workspace completo: NOT_RUN** por disciplina
  de memoria; solo el focal `-j2` (arriba).

## Veredictos (separados)

- **Corrección + bundle: medido.** Parche `0162` en `Layout.tsx`
  (`TaskPageLayer`): suprime `bg-black/25 dark:bg-black/60` solo
  cuando `coverFrame`; bundle `all_match: true` a 162 con `NOTICE`
  y conteo a 162 en el mismo commit (`eeeb7f48`).
- **Producto HDB-342: PASS** con el residual declarado: los 12
  casos desktop quedan en región ≤0,895 % y hoja ≤0,435 % salvo
  `relaciones-1440` (hoja 1,048 %, DIFERENCIA por dato, clase C,
  no repintada); franja 0,039–0,235 % frente al ~95-98 % previo;
  píxel de franja Δ0–1 frente a la referencia; clásica con su velo
  único (`oklab(0 0 0 / 0.25)`); teclado `tab_cycle`,
  `shift_tab_cycle` y `nested_dialog_cycle` PASS; a 390 deriva de
  región ≤0,059 pp frente a HDB-341.
- **Integridad del arnés: PASS.** Kit verificado por SHA, semilla/
  CLI sin mismatches, build-once con SHA coincidente, `--verify`
  con re-derivación de píxeles (18/18) y `--self-test` en verde.
