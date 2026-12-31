# HDB-355 — Separar certificación de producto y pruebas de cambio compartiendo semilla inmutable por huella

## Qué cambia

**Recogida frente a decisión de promoción.** El stage `r9-28` de
`pipeline.kts` ya solo recoge evidencia (`--self-test` + `--verify`):
un recibo rojo honesto verifica con salida 0 y las pruebas de cambio
(`contracts`, `workspace-tests`, `release-build`, `binary-identity`,
`ops-chart`, `ops-image`) ejecutan y registran sus resultados. La
decisión de promoción es el stage final `promotion`
(`--assert-pass`), que sigue bloqueando el carril con salida 1
mientras el veredicto recomputado no sea PASS (presupuestos en
fallo, formato inelegible o NOT_RUN de paridad; rechazo de HDB-347
conservado). Evidencia ejecutada sobre el recibo histórico rojo de
HDB-344: `--verify` sale 0 (`recomputed-verdict=FAIL recorded=FAIL
match=True`) y `--assert-pass` sale 1 (`BLOCKED global=FAIL`); el
self-test añade el caso `hdb355-red-collects-but-promotion-blocks`
(`verify_rc=0 assert_rc=1`).

**Semilla inmutable por huella.** `hdb308_seed.ensure_seed_cache`
publica la salida prístina de `build_seed` una sola vez bajo una
huella SHA-256 del binario probado, del fichero de semilla del kit
(`semilla.json`) y de `SEED_BUILDER_VERSION`. Cambiar el binario o la
semilla cambia la huella y por tanto invalida la caché; un acierto
re verifica la huella de árbol publicada antes de reutilizar, y una
plantilla manipulada se reconstruye en vez de reutilizarse en
silencio. Los consumidores nunca escriben en el maestro cacheado:
`copy_seed_cache` hace una copia completa independiente (sin
enlaces compartidos), así que dos copias no comparten escrituras y
las alineaciones del arnés mutan solo la copia de la corrida. El
flujo completo de HDB-344 ya consume este mecanismo con la misma
semántica anterior (alineaciones sobre la copia de trabajo, copias
`run-seed`/`cycle-seed` desde ella). Raíz de caché:
`$HDB355_SEED_CACHE_DIR` o `target/hdb355-seed-cache`.

**Evaluador parametrizado por versión.** `evaluate_global` acepta
`evaluator_version` (y la CLI `--evaluator-version` en
`--verify`/`--assert-pass`). El valor por defecto sigue siendo la
versión vigente de escritura (2), así que los recibos históricos se
evalúan exactamente igual que antes y HDB-347 queda cubierto por el
self-test. La versión 3 queda admitida como siguiente evaluador (la
misma derivación hasta que aterricen sus deltas); cualquier otra
versión es INVALID. Ningún recibo histórico se reescribe.

## Medición frío/caliente y selección por impacto

Método exacto y cifras en [`measurements.json`](measurements.json).
Resumen: construcción en frío de la semilla real (kit R9, binario
debug existente del checkout principal, SHA `bf6f2f4f…`) **29,864 s**
frente a reutilización en caliente **0,804 s** (incluye rehash del
binario y reverificación de la huella del árbol de 336 ficheros) y
copia por corrida **0,044 s**. La mutación de una copia no alteró el
maestro ni la otra copia (huella de árbol idéntica antes y después).

Selección por impacto frente a ejecución completa de control: con el
conjunto solo-compat el plan selecciona 2 de 7 suites
(`compat`, `contracts`); el conjunto real de esta entrega incluye
`pipeline.kts` (configuración) y por tanto ensancha a cobertura
completa (7 de 7, disparador `config:pipeline.kts`). Los stages
`r9-28` (recogida) y `promotion` (decisión) no pasan por el selector:
la identidad nunca se omite.

## No ejecutado (declarado)

- Corrida completa de captura de 138 casos del control global:
  NOT_RUN por escala proporcional; el recibo histórico se
  reverificó por hash y recomputación.
- Build release / carril build-once y `cargo test --workspace`:
  NOT_RUN por disciplina de memoria (la semilla se midió con el
  binario debug ya existente, declarado en el JSON).
- Corrida completa de `pipeline.kts`: NOT_RUN; solo
  `pipelinek validate` (SUCCESSFUL, salida 0).

## Verificación ejecutada

- `python3 compat/runner/hdb308_seed.py --self-test` → PASS (8
  controles: estabilidad e invalidación de huella por binario y por
  semilla, frío/caliente, aislamiento de copias, reparación de
  manipulación).
- `python3 compat/runner/hdb344_receipt.py --self-test` → PASS
  (`failures=[]`, incluidos los controles HDB-355 de versión y de
  recogida/promoción).
- `--verify` / `--assert-pass` sobre el recibo histórico: 0 / 1.
- `pipelinek validate pipeline.kts` → VALIDATION SUCCESSFUL.
- `python3 scripts/test_impact_select.py` → 90 tests OK.
- `python3 compat/runner/hdb308_receipt.py --self-test` → PASS.
