# HDB-335 — Control de aceptación global del lote (R9-28)

Este control integra la verificación del recorrido real como puerta
en PipelineK (`stage("r9-28")` en `pipeline.kts`): compara las 138
referencias completas del lote sobre **un mismo artefacto Rust**,
ejercita el ciclo de dos agentes y una persona correlacionando
proyecto, ID, revisión y recibos entre superficies según el contrato
servido de cada una, y **bloquea la aceptación global cuando el
recorrido real falla**. El veredicto de esta corrida es **FAIL
(bloqueado)**, computado desde los recibos: 67 de las 138 regiones
rompen su presupuesto y 5 ítems de paridad quedan en NOT_RUN. Ningún
FAIL se repinta como PASS; ese bloqueo es exactamente el
comportamiento que R9-28 manda construir.

## Artefacto único y referencias intocables

- Binario build-once: revisión
  `3c8e3da72e8086e2f8bdf59b8132b92fd095b9b9`, línea
  `hodei-boards 0.1.0 (revision 3c8e3da72e80, profile release)`,
  sha256 `bc8991bb2d472e9bd6b845e01fa27794356e97918a0029bebf9c8cba059e46f1`.
  Recibo build-once persistido junto a esta evidencia
  (`build-once-receipt.json`, sha256
  `dafd7fb924594977a39e401cb311e30bee73284593d96fa9be406661f3306166`,
  `artifact_matches: true` en el recibo); el binario se copió a
  `/var/mnt/DiscoAgentic/hdb335-bin/` para la corrida. El build se
  hizo con `RUSTC_WRAPPER=` vacío solo para esta corrida (nota de
  infraestructura sobre fallos de `sccache rustc` en main; el
  build-once pasó a la primera, sin presentarlo como fallo de código).
- Referencias: las 138 filas R9-28 de `matrices/Visual.csv` del kit
  (46 estados × 3 tamaños), verificadas por SHA contra los ficheros
  en `referencia/` y contra `SHA256SUMS` (138 comprobadas, 0 ausentes,
  0 alteradas; manifiesto en `reference-manifest.json`). Las
  referencias son el oráculo: **nunca se regeneran desde el
  candidato**. Las 138 capturas candidatas de esta corrida se
  persisten aquí como `<estado>-<ancho>.png`, servidas por el único
  binario anterior.
- Bundle web: huellas por fichero en el campo `bundle` del recibo
  (incluido `index.html`
  `98843b6cbd050dbe3ccf2c066895de5806ac7db9049395b046558b2d768133dd`).

## Método por región (AC4 y AC5)

Región entregada uniforme (convención HDB-334): recorte de contenido
`x=[234,W)` en escritorio y `x=[0,W)` en móvil, `y=[0,H)` (rail
R9-02 excluido). Presupuesto por región, computado en fresco:

- píxeles con diferencia RGB máxima > 32 ≤ 1 % de la región;
- bordes ≤ 4 px CSS (≤ 6 px en móvil) y colores planos ±5 RGB
  **heredados declarados** por caso desde el recibo de la tarea
  propietaria (un valor ausente haría fallar el caso en cerrado;
  en esta corrida los 138 valores existen).

Resultado: **71 REQUIERE_REVISION** (presupuesto cumplido),
**67 DIFERENCIA**. Desglose de los 67: 63 solo por píxeles, 2 por píxeles+bordes+planos, 1 por píxeles+bordes y 1 solo por bordes+planos (detalle de causas por caso en el recibo). La tabla completa por estado, tamaño y propietaria,
con el porcentaje fresco de cada región, está en
[`verdict-table.md`](verdict-table.md) y los 138 casos con región,
píxeles, bordes/planos heredados y sha del candidato en el campo
`visual.cases` del recibo. Las excepciones conocidas del lote se
recomputan en fresco y no se repintan: `execution` 1280/390
(HDB-329), `consola` (HDB-331) y la tabla transversal de HDB-334
siguen DIFERENCIA donde la medición fresca así lo dice.

Semilla de laboratorio: copia desechable construida con
`build_seed` y las alineaciones declaradas en `seed.conditions`
(placeholders retirados, dependencias restauradas, carpetas de
biblioteca y cuerpo ADR importados, propuesta de revisión acuñada
por CLI en cada copia, como en HDB-334). Capturas y ciclo corren
sobre copias separadas; el árbol del repo no se toca.

## Ciclo de dos agentes y una persona (AC2)

Sobre una copia de laboratorio (proyecto HOD), con el servidor real
del artefacto único:

1. **Crear** — Ada (agente A) por CLI: `task create` con criterio de
   aceptación → `HOD-116`.
2. **Reservar** — Ane (agente B) por API: `POST .../claim` →
   generación 1, titular Ane; se relee por API (eligibilidad) y por
   CLI (`task explain`).
3. **Proponer** — Ada por CLI: `task change preview` → token
   `hdbprev1-…`.
4. **Revisar** — Ilargia (la persona) en la GUI: bandeja de
   revisiones con el token, aplica y confirma; recibo
   `rcpt-008af635…` (visible en el panel de la GUI), revisión
   resultante `f7be33d9…`; el título aplicado se relee por CLI.
5. **Documentar** — Ane registra evidencia en GUI sobre `HOD-116` y
   queda aceptada; se relee por API (`/evidence`).
6. **Reabrir tras reiniciar** — servidor detenido y rearrancado
   sobre la misma copia: la tarea se abre en GUI (panel con el
   título revisado), CLI y API coinciden en proyecto, ID, titular
   de la reserva (generación 1) y evidencia. Lo durable tras el
   reinicio son los recibos sobre disco; el efecto simulado de
   ejecución es por proceso (declaración de HDB-329) y no se oculta.

Correlación SDK: `BoardsClient` sobre `CliTransport` (`task.view`)
relee `HOD-116` con el título revisado. Todo el ciclo está en
`cycle.steps` del recibo con resultado PASS por paso (los valores
concretos de esta corrida se leen del recibo, no de este resumen).

## Superficies según contrato y NOT_RUN honestos

| Superficie | Estado en esta corrida |
|---|---|
| GUI | Ejecutada (revisar, documentar, reabrir) |
| CLI | Ejecutada (crear, proponer, releer) |
| SDK (API + BoardsClient) | Ejecutado (reservar, releer) |
| MCP | Descubrimiento ejecutado (48 capacidades); servidor MCP en vivo NOT_RUN |
| WebMCP | Sonda en página ejecutada (`modelContext` ausente); navegador real NOT_RUN |
| Code Mode | Sonda de entorno (`ready`, ejecutor podman) y ping `pong` del trabajador ejecutados; ejecutar recetas NOT_RUN |

Los NOT_RUN (WebMCP en navegador real, recetas Code Mode, servidor
MCP en vivo, lector de pantalla real, navegador real de la persona)
están declarados con causa en `not_run` del recibo. **NOT_RUN no
suma como paridad**: por regla del control, cualquier NOT_RUN de
paridad bloquea el PASS global. No se afirma equivalencia alguna
entre superficies que no se haya medido.

## Los cinco negativos (AC3), ejecutados y cazados

Cada negativo se ejecutó en vivo contra el candidato y el control
solo lo da por cazado si la relectura independiente lo rechaza
(`negatives` del recibo, los cinco con `caught: true`):

- **Otra GUI con el mismo API**: un doble HTTP sirve un índice
  ajeno; su sha no coincide con el `index.html` del bundle probado.
- **Botón desconectado**: la llamada de aplicar se aborta en ruta
  en el navegador; la relectura CLI confirma que nada persistió.
- **Acuse sin persistencia**: la ruta de aplicar devuelve un recibo
  falsificado con HTTP 200; la relectura CLI muestra el título sin
  cambios, así que el acuse no cuenta como aplicado.
- **Duplicado**: un segundo `apply` sobre el token ya aplicado se
  rechaza (404 NOT_FOUND).
- **Agente ausente**: `claim` sin actor se rechaza (400).

Además, `--self-test` prueba offline que cada uno de esos cinco
negativos **sin cazar**, junto con un presupuesto de píxeles roto,
una herencia ausente, el NOT_RUN como paridad y un ciclo fallido,
voltea el veredicto global computado a FAIL.

## Veredicto global y bloqueo en PipelineK

El stage `r9-28` de `pipeline.kts` ejecuta `--self-test`,
`--verify` (self-hash del recibo **y recomputación del veredicto**:
un FAIL repintado como PASS haría fallar la verificación) y
`--assert-pass`, que sale con 1 mientras el veredicto computado no
sea PASS. Con la evidencia actual el stage queda **rojo esperado**:
bloquea la aceptación global hasta que las desviaciones de las
propietarias se cierren y la corrida de las 138 se refresque. Es el
contrato de R9-28, no un defecto del arnés.

Ambos modos (`--verify` y `--assert-pass`) aseveran además la forma
de la evidencia antes de admitirla: `expected_cases == 138`, las
cinco claves de negativos presentes con su `caught` registrado,
`not_run_parity_blocks_pass == True` y `failing_cases` exactamente
igual (orden y contenido) a la lista recomputada desde los casos.
Si alguna aserción se viola, salen con 1 y el mensaje
`MALFORMED-REPAINTED EVIDENCE` que nombra la aserción, distinguible
del bloqueo ordinario por veredicto FAIL (`BLOCKED global=FAIL`).
Una reescritura completa de campos con rehash del self-hash —
`expected_cases` rebajado, un negativo borrado, el flag de NOT_RUN
apagado o la lista de fallos alterada — queda cazada por estas
aserciones, probadas en `--self-test` con cuatro subchecks sobre
copias temporales rehasheadas (la evidencia persistida solo se lee).
El modelo sigue siendo self-hash: el digest cubre el cuerpo del
recibo, no una clave externa, así que la cadena de confianza última
es el repo y la revisión independiente, como en r9-01/r9-02; no se
afirma criptografía adicional. El digest tampoco cubre el código
del runner, así que este endurecimiento no exigió regenerar
`receipt.json` y los números por caso no cambian (138 casos,
71 REQUIERE_REVISION / 67 DIFERENCIA).

## Reproducir

```bash
CARGO_TARGET_DIR=/ruta/a/target-dedicado CARGO_BUILD_JOBS=2 \
  RUSTC_WRAPPER= python3 scripts/build_once.py --repo . \
  --expect-sha <sha> --receipt /ruta/build-once-receipt.json
HDB335_BUILD_ONCE=/ruta/build-once-receipt.json \
  python3 compat/runner/hdb335_receipt.py --binary /ruta/a/hodei-boards
python3 compat/runner/hdb335_receipt.py --verify compat/evidence/hdb-335/receipt.json
python3 compat/runner/hdb335_receipt.py --assert-pass compat/evidence/hdb-335/receipt.json
python3 compat/runner/hdb335_receipt.py --self-test
```

Sin parches web nuevos: la comparación fresca sobre el artefacto
único no reveló regresión atribuible a esta tarea (los 67
DIFERENCIA son las desviaciones ya medidas del lote, devueltas a
sus propietarias con puntero en cada caso). HDB-298 ya está cerrada:
esta evidencia no republica nada ni asume equivalencia de
capacidades entre superficies.
