# Evidencia HDB-308 · [Boards][R9-01] Referencia independiente y semilla Rust

Esta tarea **fija el arnés y el mapa de IDs sin rediseñar vistas**. La línea
base actual del producto Rust diverge de Studio y queda en rojo a propósito:
el veredicto de producto es `FAIL` y la integridad del arnés es `PASS`. Ambas
cosas se demuestran por separado; ninguna se maquilla.

## Dónde queda la referencia inmutable

Las 138 imágenes del kit Studio R9 **no** se empaquetan en el binario, en el
bundle web ni en este repositorio. Viven en la copia externa del kit
(`Hodei-Boards-Studio-R9.zip` extraído conservando carpetas; en la corrida
de evidencia fue `/tmp/muse-r9-PeScm1`, ruta efímera que cada revisor debe
recrear). El arnés las lee por hash desde esa copia (`--kit`) y versiona solo
sus SHA-256 y el manifiesto de 138 casos en
[`reference-manifest.json`](reference-manifest.json)
(SHA-256 del manifiesto: `e2c1dfbf…35a21`).

- `SHA256SUMS` del kit: 179 entradas, SHA-256
  `72b11fe8e0fc160ec960e17b9c51bac712e43f53312c158f85c2e3eb56dc16ed`.
- `matrices/Visual.csv`: 363 filas que reutilizan **138 referencias únicas**;
  R9-01 aporta 6 filas (board/detalle × 3 tamaños) y R9-28 las 138.
- Verificación: las 138 referencias coinciden en disco, en `Visual.csv` y en
  `SHA256SUMS` (12 109 959 bytes). Una referencia sustituida invalida el
  ensayo (negativo b2).

## Identidad del artefacto probado

| Elemento | Valor |
| --- | --- |
| HEAD del recibo | `f9c73b85b407…` (commit del arnés) |
| Binario (build-once) | SHA-256 `2845db98ab25136444621723a4d53813a4f3a271465d3ce6a2cee07975d71920`, 35 400 792 bytes |
| Recibo build-once | [`build-once-receipt.json`](build-once-receipt.json), SHA-256 `0e5b7f58f9c8b0b01424bc0231657d4d8fc4bcca42462e2f9cae51d7fbde49a9`; su artefacto coincide con el binario |
| Bundle web | `manifest.json` `15551809…a5ec51`; `chunk-sv6qq5ky.js` `32c4b5ce…fc68` (el mismo que anotó el laboratorio del kit); `chunk-t03whq8k.css` `123a8a52…e6f6` |
| Recibo de esta tarea | [`receipt.json`](receipt.json) SHA-256 `24e93aee…bb65e0`; autohash interno `55bac28c…039` |
| Entorno fijo | Chromium 160.0.8195.19 (Playwright), es-ES, Europe/Madrid, tema claro, reloj fijo 2026-12-29T12:00:00Z |

La compilación build-once usó un `CARGO_TARGET_DIR` dedicado dentro del
worktree (`target/`, ignorado por git) porque el target compartido conservaba
el marcador de otro `Cargo.lock`
(`lock-cache-mismatch` de `scripts/build_once.py`); no se limpió el target
compartido. `cargo` corrió en serie con `CARGO_BUILD_JOBS=2`.

## Cómo se reproduce

```bash
# 1) Compilar el binario de identidad (árbol limpio, -j2, en serie)
CARGO_BUILD_JOBS=2 python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)"

# 2) Extraer el kit conservando carpetas y verificar sus hashes
sha256sum -c SHA256SUMS   # en la raíz del kit extraído

# 3) Corrida completa (semilla temporal + GUI real + negativos)
python3 compat/runner/hdb308_receipt.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --kit /ruta/al/kit-extraido

# 4) Verificación sin conexión (también pasa por PipelineK, etapa r9-01)
python3 compat/runner/hdb308_receipt.py --self-test
python3 compat/runner/hdb308_receipt.py --verify compat/evidence/hdb-308/receipt.json
```

Códigos de salida del arnés: `0` si la integridad del arnés se sostiene (el
veredicto de producto viaja dentro del recibo), `1` si la integridad falla o
si se pasa `--strict-product` y el producto no supera el umbral, `2` si falta
binario, kit o navegador (BLOCKED nunca se lee como PASS).

## Resultado por criterio de aceptación

| Criterio | Resultado |
| --- | --- |
| AC1 Tablero 4/3/3, panel HOD-101, tres proyectos, actor Ilargia, referencia fuera del bundle | Semilla importada solo en temporales: HOD con 4 Pendiente / 3 En curso / 3 Terminada (incluida la subtarea), PK y ND creados; el DOM del tablero real confirma `HOD-101` e `Ilargia`. Las 138 PNG no están en el binario/bundle/repo (solo hashes) |
| AC2 Semilla solo en directorio de prueba; GUI desde el binario; IDs/relaciones/criterios vs CLI tras reinicio | 16 tareas comparadas por procesos CLI nuevos tras detener el servidor: 0 mismatches (título, estado, asignado, etiquetas, prioridad, padre, dependencias, documentación, textos y checks de AC/DoD, archivado). Mapa explícito en `receipt.json → seed.tasks` |
| AC3 Negativos separados; ningún ejemplo llega al proyecto del usuario | (a) Etiqueta `GuiOnly308` añadida solo desde el control visible de la GUI: la CLI la muestra y el comparador la declara divergencia. (b) Recibo falsificado: `--verify` sale 1 por autohash; un byte sustituido en `board-1440.png` invalida la referencia. Aislamiento: workdir temporal borrado, `backlog/` del usuario y `git status` (fuera de esta evidencia) intactos |
| AC4 Captura y línea base en rojo sin cambiarla; R9-01 en Visual/Recorridos a 1440×900, 1280×720, 390×844 | 6/6 casos `DIFERENCIA` (ver tabla visual); no se tocó ninguna vista |
| AC5 138 casos generados y comparados dos veces en entorno fijo; referencia sustituida invalida; inicial en rojo | Manifiesto de 138 casos verificado por hash dos veces dentro de la corrida (run1/run2 byte a byte idénticos en los 6 PNG) y repetido en dos corridas independientes posteriores con veredictos estables; producto en rojo |

### Dimensión visual (R9-01, umbral RGB 32, máximo 1 %)

| Estado | Tamaño | % píxeles sobre umbral | Veredicto |
| --- | --- | --- | --- |
| board | 1440×900 | 9,7177 | DIFERENCIA |
| board | 1280×720 | 12,464 | DIFERENCIA |
| board | 390×844 | 14,5686 | DIFERENCIA |
| detalle | 1440×900 | 29,4292 | DIFERENCIA |
| detalle | 1280×720 | 38,681 | DIFERENCIA |
| detalle | 390×844 | 10,9494 | DIFERENCIA |

Las magnitudes son coherentes con la tabla del kit (`Encaje.md`: tablero
1440 = 10,23 %, 1280 = 13,08 %, 390 = 13,61 %; inspector 1440 = 30,22 %): la
GUI actual sirve el cliente inglés «Backlog.md» con columnas en español
sembradas, no el Studio «Montañas». Corregir eso es R9-02…R9-28, no esta
tarea.

## NOT_RUN y límites honestos de esta evidencia

- **132 de 138 referencias: NOT_RUN.** R9-01 compara solo sus 6 filas
  (board/detalle). Las demás superficies se capturan en R9-02…R9-28; el
  manifiesto de 138 ya queda generado y verificado por hash.
- **UX (teclado, foco, lector): NOT_RUN** en R9-01; corresponde a R9-27. El
  arnés registra conteos DOM del tablero y la ruta `?task=` del panel, no
  un recorrido de accesibilidad.
- **Geometría fina por regiones** (`Geometria.csv`, recortes por elemento):
  no medida en R9-01; el comparador es de fotograma completo, como el
  diagnóstico del kit. La segmentación por regiones es R9-28.
- **Dependencias entre proyectos** (HOD-101→ND-101, HOD-102→PK-101): no
  tienen almacén único en el modelo Rust de un proyecto; quedan registradas
  como enlaces cruzados en el mapa, no como dependencias CLI. La
  dependencia interna HOD-116→HOD-101 sí es real (`HOD-104.1` depende de
  `HOD-101`).
- **Numeración de la subtarea:** el asignador Rust genera `HOD-104.1`, no el
  plano `HOD-116` de Studio; el mapa puentea ambas claves. Para alcanzar
  `HOD-101` exacto se crearon y archivaron tareas placeholder dentro del
  temporal (106 archivadas en HOD); todo ello se borra con el workdir.
- **Cuerpo de la decisión ADR, propuesta seed 1 y evidencia de expediente:**
  no importados (alcance R9-14/R9-20/R9-11), anotados en el mapa, no
  presentados como hechos.
- **Variación entre invocaciones:** dentro de una corrida, run1 y run2 son
  byte a byte idénticos. En dos corridas independientes posteriores los
  porcentajes de `detalle` variaron en ±0,01 puntos (unas decenas de
  píxeles: 29,4292→29,43→29,4295 en 1440; 10,9494→10,9621→10,9579 en 390)
  con veredictos estables. Queda registrado, no maquillado.

## Reversión

Revertir los commits de `task/hdb-308` retira arnés, etapa PipelineK y esta
evidencia. La referencia externa y los temporales no dejan resto en el
proyecto del usuario ni en el bundle.
