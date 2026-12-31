# HDB-350 — Mediciones antes/despues

La ruta `GET /api/tasks` ejecutaba la lectura síncrona del corpus
directamente sobre el worker async. Tras HDB-349 esa lectura ya es
barata (un índice por petición), pero una lista grande seguía
ocupando un worker durante decenas de milisegundos por petición.

**Decisión: construir el ejecutor acotado.** Con 4 workers y 20
listas grandes activas, la p95 de las lecturas pequeñas pasó de
61 ms en solitario a 199 ms, y con 80 listas alcanzó 685 ms. Con el
pool acotado (4 lecturas de lista concurrentes como máximo), la
p50 bajo 20 listas bajó de 131 ms a 58 ms y la p95 de saturación
de 685 ms a 228 ms, sin regresión en solitario y con JSON
equivalente antes/después.

El detalle completo (método, escenarios S0–S5, hashes de binarios
y resultados a 64 y 4 workers) está en `measurements.json`. Los
focales de concurrencia y cancelación viven en
`crates/hodei-boards/tests/api_tasks_read_concurrency.rs` y en los
tests unitarios del pool en `routes_tasks.rs`.

Residuo fuera de alcance: el detalle y las colecciones
(archived/drafts) conservan la ruta síncrona; su propia carga del
corpus domina la latencia restante en máquinas pequeñas.
