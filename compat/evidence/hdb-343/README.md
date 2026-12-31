# HDB-343 — Tematizar el topbar con la clase `.dark` y tokens studio en modo oscuro

Con el tema oscuro activo, la cabecera Studio se servía en blanco
`rgb(255,255,255)` pese al cuerpo oscuro, frente a la referencia
tematizada `(28,37,55)`. Medido en HDB-341 (dictamen goldfish con
recomputo propio): la franja superior aportaba 6,651 (1440), 8,311
(1280) y 11,682 (390, la barra envuelve hasta ~y=99) de los
7,775/9,499/14,804 puntos de exceso del estado `oscuro`. El mecanismo
real no es `data-theme` (0 ocurrencias en CSS/JS; `htmlTheme=null` en
las sondas) sino la clase `.dark` en `<html>`; una implementación
literal sobre `data-theme` no cambiaría nada y no se ha hecho.

## Corrección (parche web `0163`, propietario `studio-topbar.css`)

Dónde se pintaba el blanco: `.studio-topbar` (parche `0038` de
HDB-310) declaraba `background: #ffffff` fijo para la barra y para
sus botones, sin variante oscura, mientras el resto de superficies
Studio ya redefinía sus tokens bajo `.dark` (`.dark
.studio-settings-root` del parche `0046`: `--studio-paper: #1c2537`,
`--studio-line: #36425a`, `--studio-ink: #f2f5ff`, … — los valores
`.dark` del prototipo).

Corrección mínima con el patrón existente, sin paleta paralela ni
atributo nuevo:

- token nuevo `--studio-topbar-paper: #ffffff` en `.studio-topbar`
  (en claro, sin cambio) consumido por el fondo de la barra, el
  fondo de sus botones y el hover de botón deshabilitado, como el
  `#topbar` del prototipo consume `var(--paper)`;
- bloque `.dark .studio-topbar` que redefine los tokens
  `--studio-topbar-*` con los valores oscuros ya versionados en
  `.dark .studio-settings-root` (`paper #1c2537`, `line #36425a`,
  `ink #f2f5ff`, `tint #342f59`, `accent #b8afff`), para que barra,
  botones, texto y borde queden legibles en oscuro en lugar del
  blanco fijo.

Serie web: 163 parches (`0163` nuevo, sin renumerar), bundle
reconstruido con `all_match: true`, `NOTICE.md` y el conteo de
`capability_traversal` (162 → 163) actualizados en el mismo commit
que el parche (`2386724d`). Delta de assets frente a 0162: CSS
502604 → 502865 bytes (sha256 `f004da88…`), JS byte-idéntico
(7830680 bytes, `9cc75dbb…`), `index.html` y favicon idénticos.

## Remedida del estado oscuro (fresco contra el kit)

Región entregada x=[234,W) escritorio / x=[0,W) móvil, píxeles con
dif. RGB máx. >32. «Antes» = HDB-341 persistido (recibo y PNG,
solo lectura; la franja «antes» se re-deriva aquí desde esos PNG
frente al kit). Referencias R9-28 `referencia/estados/oscuro-*.png`
(matrices `Visual.csv`, verificadas por SHA).

| Caso | Región antes → después (%) | Franja antes → después (pts) | Fondo computado | Token papel | Muestras franja Δ |
| --- | --- | --- | --- | --- | --- |
| oscuro-1440 | 7,775 → 1,146 | 6,651 → 0,022 | `rgb(28, 37, 55)` | `#1c2537` | 0 |
| oscuro-1280 | 9,499 → 1,221 | 8,311 → 0,032 | `rgb(28, 37, 55)` | `#1c2537` | 0 |
| oscuro-390 | 14,804 → 3,253 | 11,682 → 0,131 | `rgb(28, 37, 55)` | `#1c2537` | 0 |

Sonda DOM en los tres tamaños: `<html class="dark">`,
`data-theme=null`, cabecera `studio-topbar` con
`backgroundColor rgb(28, 37, 55)`, borde `rgb(54, 66, 90)` (el
`#36425a` de la referencia), botón no plano con el mismo fondo
oscuro y texto `rgb(242, 245, 255)`. Las muestras de píxel de la
franja (fila de fondo puro y fila de borde) igualan a la referencia
con Δ máx. 0 en los tres tamaños.

**Expectativa honesta cumplida sin maquillar:** tras el arreglo,
`oscuro` **sigue DIFERENCIA** en los tres tamaños por el residual
de dato medido por el goldfish de HDB-341 (1,124/1,188/3,122
puntos). El residual fresco medido aquí es 1,146/1,221/3,253 %
(delta frente al residual esperado: +0,022/+0,033/+0,131 puntos,
la propia franja residual). El parche cierra el sub-defecto de
tema (la franja superior: −6,629/−8,278/−11,551 puntos de región),
no voltea el veredicto del estado oscuro; ningún FAIL se ha
convertido en PASS sin recomputar.

## Tema claro: sin regresión (medido)

`settings-1440` en claro sobre este binario: fondo computado
`rgb(255, 255, 255)`, token papel `#fff` (blanco actual), región
1,130 % — deriva 0,000 puntos frente al 1,130 % de HDB-341 y PNG
**byte-idéntico** al persistido en HDB-341 (`settings-1440.png`,
sha256 `e3aa8f58…` en ambos; delta de píxeles 0,0 %). La captura
clara de esta corrida se persiste como `settings-claro-1440.png`.

## Superficie oscura adicional con la misma barra

Tablero (`/projects/hod/board`) en oscuro a 1440
(`tablero-oscuro-1440.png`): la cabecera comparte fondo computado
`rgb(28, 37, 55)` / token `#1c2537` y las muestras de la franja en
el PNG igualan `(28,37,55)` con Δ 0. Sin regresión nueva en esta
superficie.

## Verificación ejecutada

- **Build-once PASS** con SHA persistido (no `NOT_FOUND`):
  [`build-once-receipt.json`](build-once-receipt.json), artefacto
  sha256 `4886be9f…` (38284760 bytes), fuente limpia `35fa17bb`
  (arnés + parche 0163; `dirty: false`), perfil release. Copia en
  disco grande `/var/mnt/DiscoAgentic/hdb343-bin/hodei-boards`
  (mismo sha256). Builds propios con `RUSTC_WRAPPER=` vacío y
  `CARGO_BUILD_JOBS=2` solo en esta corrida (nota de infraestructura
  `sccache` declarada en el objetivo; no es un fallo de código).
- **Focal `capability_traversal` PASS 9/9 a 163**, salida en
  [`capability-traversal.txt`](capability-traversal.txt). Nada de
  `cargo test` del workspace: solo el focal `-j2`.
- **Arnés**: `--verify` PASS con re-derivación de píxeles desde los
  PNG persistidos frente al kit (4 re-derivaciones: región y franja
  de los 3 `oscuro` + región y delta de `settings-claro-1440`;
  salida en [`verify.txt`](verify.txt)) y `--self-test` en verde
  ([`self-test.txt`](self-test.txt)): auto-hash, forjado detectado,
  sonda blanca en oscuro rechazada, franja abierta detectada, lista
  de fallos repintada y porcentaje manipulado detectados.
- **Bundle**: `all_match: true` a 163 parches en el commit del
  parche (`2386724d`), con `NOTICE.md` y conteo a 163.
- **Puertas de memoria**: `MemAvailable` ≥20 GiB antes de cada
  paso (62–68 GiB). Ajenos intactos (servidores y `rustc` ajenos
  sin tocar); sin servidores propios residuales (comprobado tras
  las corridas: solo quedan los ajenos).
- **Correcciones del arnés durante la evidencia** (solo
  `compat/runner/hdb343_receipt.py`, sin tocar producto ni el
  binario ya construido, como en HDB-342): la sonda acepta la forma
  corta `#fff` que el CSS minificado emite para el token papel en
  claro (primera corrida: claro byte-idéntico a HDB-341 pero
  marcado FAIL por esa normalización; corregida y re-ejecutada) y
  la sonda de botón prefiere un botón no plano (los planos son
  transparentes por diseño). Ningún porcentaje se repintó: las
  corridas del arnés están reflejadas en el recibo final por su
  sonda/re-derivación, no por ajuste de umbrales de píxel.

## Reproducir

```bash
free -h   # MemAvailable debe ser >= 20 GiB antes de cada corrida
TMPDIR=/ruta/disco-grande CARGO_TARGET_DIR=/ruta/target-dedicado \
CARGO_BUILD_JOBS=2 RUSTC_WRAPPER= \
  python3 scripts/build_once.py --repo . \
  --expect-sha <fuente-limpia> --target x86_64-unknown-linux-gnu \
  --receipt compat/evidence/hdb-343/build-once-receipt.json
TMPDIR=/ruta/disco-grande CARGO_TARGET_DIR=/ruta/target-dedicado \
CARGO_BUILD_JOBS=2 RUSTC_WRAPPER= \
  cargo test -j2 -p hodei-boards --test capability_traversal
HDB343_BUILD_ONCE=$PWD/compat/evidence/hdb-343/build-once-receipt.json \
  python3 compat/runner/hdb343_receipt.py \
  --binary /ruta/copia/hodei-boards --strict-product
python3 compat/runner/hdb343_receipt.py --verify compat/evidence/hdb-343/receipt.json
python3 compat/runner/hdb343_receipt.py --self-test
```

## NOT_RUN declarados

- **Lector de pantalla real: NOT_RUN.** Sin canal de captura de voz
  en el arnés headless (Orca presente, no conducido; misma causa
  que HDB-334/339/340/342). Sustituto: inventario DOM de la
  cabecera y tokens computados registrados en las sondas.
- **Pintura en píxeles del anillo de foco: NOT_RUN.** El parche es
  solo CSS de color en la cabecera; el JS del bundle es
  byte-idéntico (mismo sha256 que en HDB-342) y las secuencias de
  teclado de HDB-339 no se re-ejecutan porque el cambio no toca JS
  ni foco.
- **Navegador real fuera de Chromium: NOT_RUN.** Solo Chromium
  headless vía Playwright ejercitado.
- **Revisión independiente en frío del parche 0163: NOT_RUN.** El
  alcance lo fijó el dictamen goldfish de HDB-341; una re-revisión
  independiente del propio 0163 no se ha ejecutado.
- **`cargo test` del workspace completo: NOT_RUN** por disciplina
  de memoria; solo el focal `-j2` (arriba).

## Veredictos (separados)

- **Corrección + bundle: medido.** Parche `0163` en
  `studio-topbar.css`: fondo (barra y botones) vía
  `--studio-topbar-paper` bajo `.dark .studio-topbar` con los
  valores oscuros ya versionados; bundle `all_match: true` a 163
  con `NOTICE` y conteo a 163 en el mismo commit (`2386724d`).
- **Producto HDB-343: PASS con el residual declarado.** Franja
  superior 6,651/8,311/11,682 → 0,022/0,032/0,131 puntos; fondo
  oscuro computado y en píxeles (Δ 0) a 1440/1280/390; claro
  byte-idéntico a HDB-341; tablero oscuro con la barra corregida.
  `oscuro` **sigue DIFERENCIA** en los tres tamaños (residual de
  dato 1,146/1,221/3,253 %, clase C de HDB-341, no repintado): el
  arreglo cierra el sub-defecto de tema, no voltea el veredicto.
- **Integridad del arnés: PASS.** Kit verificado por SHA, semilla/
  CLI sin mismatches, build-once con SHA coincidente, `--verify`
  con re-derivación de píxeles y `--self-test` en verde.
