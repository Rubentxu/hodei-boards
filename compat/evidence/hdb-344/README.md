# HDB-344 — Re-ejecución del control global R9-28 sobre el artefacto corregido (paridad visual)

Re-corrida del control global de HDB-335 sobre **un único artefacto
build-once de esta base** (`9048c10d`, bundle 163 con los parches `0162`
velo único y `0163` topbar oscuro), con la misma lógica endurecida:
`evaluate_global` + `structural_errors` (`expected_cases==138`, cinco
claves de negativos, `not_run_parity_blocks_pass==True`,
`failing_cases` == lista recomputada; el tampering se caza en ambos
modos). Las 138 referencias del kit (`/tmp/muse-r9-85Tbsb`) se
verificaron por SHA contra `Visual.csv` (138/138) y **no se regeneró
ninguna desde el candidato**. Las 138 capturas son frescas de esta
corrida (velo y oscuro incluidos; no se heredan PNG de HDB-341/342/343
como si fueran de este artefacto). La evidencia histórica de HDB-335
queda intacta; el stage `r9-28` de `pipeline.kts` invoca ahora esta
corrida.

## Resultado medido (sin forzar el número esperado)

| | HDB-335 (bc8991bb, bundle 158) | HDB-341 (clasificación) | **HDB-344 (907583f1…, bundle 163)** |
| --- | --- | --- | --- |
| REQUIERE_REVISION | 71 | 72 | **81** |
| DIFERENCIA | 67 | 66 | **57** |
| NOT_RUN (captura) | 0 | 0 | **0** |

Veredicto global: **FAIL bloqueante** (57 presupuestos de
región en fallo + 5 NOT_RUN de paridad). Tabla v3 completa por
estado/tamaño/propietaria enlazada al SHA del artefacto en
[`tabla-v3.md`](tabla-v3.md); recibo en [`receipt.json`](receipt.json)
(sha256 `fddf6efe…`, auto-hash verificado).

Volteos frente a HDB-335 (10, todos DIFERENCIA → REQUIERE_REVISION, la
clase B del velo de HDB-342 en escritorio): `conversacion-1440`
(18,011 → 0,176 %), `conversacion-1280` (6,280 → 0,201 %),
`ejecucion-1440/1280` (los mismos valores: misma pantalla servida),
`expediente-1440` (18,111 → 0,280 %), `expediente-1280` (6,425 →
0,351 %), `relaciones-1440` (18,730 → 0,895 %), `relaciones-1280`
(6,461 → 0,383 %), `responder-1440` (18,612 → 0,143 %) y
`responder-1280` (6,424 → 0,205 %).

- `relaciones-1440` junto al umbral: el lado no cambia entre
  remedidas; cambia el criterio aplicado a la misma medición.
  Recomputo sobre las dos PNG persistidas frente al kit: HDB-342,
  región x=[234,1440) 9.716 px = 0,895 %, franja x=[234,460) 477 px =
  0,235 %, hoja x=[460,1440) 9.239 px = 1,048 %; HDB-344, región
  9.714 px = 0,895 %, franja 477 px idénticos (0,235 %), hoja
  9.237 px = 1,047 %. Las dos PNG difieren en solo 254 px >32 (una
  línea de texto): no hay diferencia de estado que explique un
  volteo. Esta corrida global aplica el presupuesto R9-28 de región
  (0,895 % ≤ 1 % ⇒ REQUIERE_REVISION); la remedida focal de HDB-342
  aplicaba además el criterio de hoja (1,048 % ⇒ DIFERENCIA en su
  recibo). Bajo el criterio de hoja serían 58 DIFERENCIA (y 80
  REQUIERE_REVISION); el FAIL global no cambia en ningún criterio.
- `detalle-390` sigue DIFERENCIA (0,928 % de píxel fresco): su
  presupuesto heredado de borde/plano de HDB-314 (59,0 px / 32 RGB)
  ya lo marcaba DIFERENCIA en la lógica de HDB-335; en la tabla de
  HDB-341 figuraba REQUIERE_REVISION por la clase A conforme del
  dictamen. No hay volteo real frente a 335.
- `oscuro` sigue DIFERENCIA en los tres tamaños con los mismos
  residuales de dato de HDB-343 (1,146 / 1,221 / 3,253 %); el
  sub-defecto de tema lo cerró el parche `0163`, no este control.
- Las restantes 47 DIFERENCIA son la clase C inherente de HDB-341,
  recomputadas en fresco y devueltas a sus propietarias (ver tabla).

## Ciclo AC2 y negativos AC3: re-ejecutados en vivo

El arnés heredado de HDB-335 contiene íntegros el ciclo de dos agentes
+ persona y los cinco negativos, así que esta corrida los **re-ejecuta
contra este artefacto** (supera el mínimo «heredado + spot-check»):

- Ciclo **PASS**: crear (Ada, CLI) → reservar (Ane, API) → proponer
  (Ada, CLI) → revisar y aplicar (Ilargia, GUI) → documentar (Ane →
  Ilargia, GUI) → releer por SDK BoardsClient → **reabrir tras
  reiniciar el servidor** con mismo ID, título revisado y titular de
  claim correlados en CLI, API y GUI.
- Negativos **los cinco cazados**: otra GUI con el mismo API (doble
  mock con índice ajeno ≠ bundle), botón desconectado (apply abortado
  en ruta, sin persistencia releída por CLI), acuse sin persistencia
  (recibo 200 forjado en ruta, CLI sin cambios), duplicado (segundo
  apply del token aplicado rechazado) y agente ausente (claim sin
  actor rechazado). Detalle por negativo en `receipt.json → negatives`.

Las superficies de comportamiento no cambiaron con `0162`/`0163`
(velo y tema: presentación), pero no se da nada por heredado sin
haberlo corrido: todo lo ejecutable se ejecutó.

## NOT_RUN heredados de HDB-335 (bloquean el PASS por regla)

Declarados con la misma causa que en HDB-335 y **sin convertirlos en
paridad**: MCP como servidor de herramientas en vivo (solo
descubrimiento `capabilities discover`), WebMCP en navegador real
(solo sonda `navigator.modelContext`), ejecución de recetas Code Mode
(solo sonda de entorno + ping del worker), lector de pantalla real y
navegador real de la persona fuera de Chromium headless. Ver
`receipt.json → not_run` (5 ítems,
`not_run_parity_blocks_pass: true`).

## Verificación ejecutada

- **Build-once PASS** con SHA persistido (no `NOT_FOUND`):
  [`build-once-receipt.json`](build-once-receipt.json), artefacto
  sha256 `907583f1…` (38284760 bytes), fuente limpia `9048c10d`
  (`dirty: false`). Copia en disco grande
  `/var/mnt/DiscoAgentic/hdb344-bin/hodei-boards` (mismo sha256).
  Builds propios con `RUSTC_WRAPPER=` vacío y `CARGO_BUILD_JOBS=2`
  solo en esta corrida (nota de infraestructura `sccache` declarada
  en el objetivo), `CARGO_TARGET_DIR` dedicado en disco grande.
- **Tres modos del arnés nuevo**: `--verify` exit 0
  ([`verify.txt`](verify.txt): recomputado FAIL == registrado FAIL),
  `--assert-pass` exit 1 ([`assert-pass.txt`](assert-pass.txt): el
  exit del veredicto computado, FAIL bloqueante) y `--self-test`
  exit 0 ([`self-test.txt`](self-test.txt): incluidos los subchecks
  de tampering sobre el recibo real, cazados en ambos modos).
- **Puertas de memoria**: `MemAvailable` 61–65 GiB antes del build y
  de la corrida (≥20 GiB); ningún `rustc` ajeno tocado; servidores
  propios detenidos al cierre de cada fase.
- **Corrección del arnés durante la evidencia** (solo
  `compat/runner/hdb344_receipt.py`): la primera corrida completa
  dejó `plan-1440` en NOT_RUN por un fallo transitorio de protocolo
  de Chromium («Unable to capture screenshot»); se añadió un único
  reintento de captura con re-preparación del estado (sin tocar
  umbrales) y se re-ejecutó la corrida completa persistida, en la
  que ningún reintento llegó a dispararse. Ningún porcentaje se
  repintó: el NOT_RUN transitorio se declara aquí y no se heredó
  como veredicto.
- **Cableado del stage `r9-28`**: invoca el runner y la evidencia de
  esta tarea con la convención `--self-test` / `--verify` /
  `--assert-pass`; verificado por lectura del bloque y por la
  corrida directa de los tres modos sobre el recibo persistido, y
  `pipelinek validate pipeline.kts` → `VALIDATION SUCCESSFUL`
  (exit 0, sin lanzar la lane); los demás stages quedan intactos.

## Reproducir

```bash
free -h   # MemAvailable debe ser >= 20 GiB antes de cada corrida
TMPDIR=/ruta/disco-grande CARGO_TARGET_DIR=/ruta/target-dedicado \
CARGO_BUILD_JOBS=2 RUSTC_WRAPPER= \
  python3 scripts/build_once.py --repo . \
  --expect-sha 9048c10d --target x86_64-unknown-linux-gnu \
  --receipt compat/evidence/hdb-344/build-once-receipt.json
HDB344_BUILD_ONCE=$PWD/compat/evidence/hdb-344/build-once-receipt.json \
  python3 compat/runner/hdb344_receipt.py \
  --binary /ruta/copia/hodei-boards --kit /tmp/muse-r9-85Tbsb \
  --out compat/evidence/hdb-344
python3 compat/runner/hdb344_receipt.py --verify compat/evidence/hdb-344/receipt.json
python3 compat/runner/hdb344_receipt.py --assert-pass compat/evidence/hdb-344/receipt.json
python3 compat/runner/hdb344_receipt.py --self-test
```

## Veredictos (separados)

- **Control R9-28 sobre bundle 163: FAIL medido, bloqueante.** 81
  REQUIERE_REVISION / 57 DIFERENCIA de 138; el veredicto lo computa
  `evaluate_global` desde las capturas frescas y los NOT_RUN de
  paridad. Ningún FAIL se ha convertido en PASS sin recomputar.
- **Integridad del arnés: PASS.** Kit 138/138 por SHA, semilla/CLI sin
  mismatches, build-once con SHA coincidente, `--verify` exit 0 con
  recomputación, `--self-test` en verde con tampering cazado.
- **Ciclo y negativos: PASS re-ejecutados** (detalle arriba).
- **Aceptación global: BLOQUEADA** por los 57 presupuestos y los 5
  NOT_RUN, igual que dictaba el contrato R9-28.
