# HDB-363 — R11-G: regresión y coste a escala (1.000 / 10.000 / 100.000 tareas) en release

## Qué se mide

Coste real del servidor Rust `hodei-boards browser` compilado en **release**
sobre corpus sintéticos de 1.000, 10.000 y 100.000 tareas:

- arranque **frío** (caché de lectura vacía: la primera petición la
  construye) frente a **caliente** (caché poblada);
- p95 por endpoint del tablero (`/api/board/summary`,
  `/api/board/cards` por columna y global, `/api/history/tasks` con y
  sin `scope=completed`), 30 muestras tras 2 de calentamiento;
- bytes de respuesta de cada entrada y transferencia real del navegador
  en `/board` (datos API separados del shell estático);
- aperturas de Markdown con `strace -f` en ejecuciones dedicadas
  (fría y caliente), restando la línea base del watcher de arranque;
- memoria del servidor (VmHWM/VmRSS), heap JS tras GC, nodos DOM,
  peticiones totales y peticiones de corpus completo
  (`/api/tasks`, `/api/search`) en Chromium headless (Playwright) a
  1440×900 y 390×844.

La evidencia cruda está en [`measurements.json`](measurements.json)
(esquema `hodei-boards/hdb363-scale-evidence@1`). Los scripts que la
producen son [`scripts/hdb363_scale_bench.py`](../../../scripts/hdb363_scale_bench.py)
y [`scripts/hdb363_browser_probe.mjs`](../../../scripts/hdb363_browser_probe.mjs).
Ningún corpus sintético se commitea: se genera en `--work-dir`
(`/var/tmp/hdb363-bench`, fuera del repo) y puede borrarse tras medir.

## Comando exacto y entorno

Build release (objetivo dedicado, en serie `-j2`, `--locked --offline`):

```bash
cd hodei-boards
CARGO_TARGET_DIR=/var/mnt/DiscoChino2-fast/cargo-targets-hdb363 \
  cargo build --release -p hodei-boards --locked --offline -j2
```

Binario medido: `/var/mnt/DiscoChino2-fast/cargo-targets-hdb363/release/hodei-boards`
(41.422.552 bytes, SHA-256 `458ed9e647144165d4ef4c1599519b22268bba07648fb7b50d551bd553e736f7`),
`hodei-boards 0.1.0 (revision 414bfbca770a, profile release)`, `gitHead`
`414bfbca770a5be129d2ced95577e22a380a54be`.

Comando de medición (tal cual quedó registrado en `measurements.json`):

```bash
python3 scripts/hdb363_scale_bench.py \
  --binary /var/mnt/DiscoChino2-fast/cargo-targets-hdb363/release/hodei-boards \
  --work-dir /var/tmp/hdb363-bench \
  --out compat/evidence/hdb-363/measurements.json \
  --iterations 30 --reuse-corpus
```

`--reuse-corpus` reutiliza el corpus determinista por posición ya
generado en el mismo `--work-dir` (marcador `.hdb363-generated`); sin
esa bandera se regenera desde cero con el mismo generador. Ejecución:
2027-01-01T01:08:24Z → 01:13:45Z (5 min 21 s).

Entorno: Linux 7.3.9-ogc1.1.fc45.x86_64, Intel Xeon E5-2682 v4 @ 2,50 GHz,
64 CPU lógicas, 94,2 GiB de RAM, rustc 1.99.0, Python 3.15.3, Bun 1.3.13,
Node v25.9.0, Chromium headless 161.0.8219.4 vía Playwright.

## Supuestos declarados (sintético frente a real)

- **Corpus sintético por posición**, no el backlog real del home repo
  (que no se toca): 58 % `To Do`, 30 % `In Progress`, 7 % `Done`
  activas con `completed_at`, 5 % archivadas en `archive/tasks` con
  `completed_at` y `archived_at`; `ordinal` = posición; sellos
  crecientes con la posición; prefijo `task`; 3 estados configurados.
- Un fichero Markdown por tarea (~376 bytes de media), cuerpos con
  Description y un criterio de aceptación. El backlog real tiene
  documentos, decisiones, milestones, drafts, claims y cuerpos mucho más
  largos: los números **no** extrapolan coste de documentos reales ni de
  claims concurrentes.
- **p95** = nearest-rank sobre 30 muestras calientes por endpoint tras 2
  de calentamiento; latencias cliente-servidor por HTTP en loopback
  (incluye serialización JSON y red local).
- **Frío** = servidor recién arrancado con `HODEI_BOARDS_CACHE_DIR`
  vacío (la primera petición construye la caché). **Caliente** = servidor
  re-arrancado con la caché poblada.
- **Aperturas de Markdown**: `strace -f -e trace=openat,open -y` en
  ejecuciones dedicadas; se resta la línea base de arranque del watcher
  (abre todos los `.md` una vez antes de escuchar, con o sin caché). La
  línea base espera a que el watcher complete el escaneo (se observó que
  un corte fijo de 0,5 s la truncaba a 79.358 de 100.000 en la escala
  máxima e inflaba falsamente las aperturas «por petición»; corregido).
- **Bytes del navegador**: `transferSize` de Resource Timing y
  navegación con caché deshabilitada en contexto nuevo; los datos
  `/api/*` se reportan por separado del **shell estático** (bundle JS
  de 7,89 MB + CSS 503 KB + shim + HTML = 8.422.695 bytes constantes),
  que es el cliente web preexistente, no corpus. A 1.000 tareas el shell
  (8,42 MB) es mayor que el corpus entero (0,37 MB); por eso AC2 se
  evalúa sobre datos API, peticiones y ratio a escala máxima.
- **DOM/heap**: contadores CDP (`Memory.getDOMCounters`,
  `HeapProfiler.collectGarbage` + `Runtime.getHeapUsage`).
- Viewports: 1440×900 (escritorio) y 390×844 (móvil); Chromium headless.

## Tabla de mediciones

Límites declarados antes de medir en `BUDGETS` de
`scripts/hdb363_scale_bench.py`: `warmP95Ms=1000`,
`coldCacheBuildMs=20000`, `serverPeakRssMiB=1024`,
`browserJsHeapMiB=32`, `browserDomNodes=4000`,
`browserBoardTransferKiB=512`, `boardApiEntryBytes=256 KiB`,
`fullCorpusApiRequests=0`,
`boardBrowserTransferPctOfCorpusAtMaxScale=1 %`.

### Escala y arranque

| Escala | Ficheros / corpus | Frío: ready / summary / total (4 entradas) | Caliente: ready / total (4 entradas) | p95 peor (ms) |
| --- | --- | --- | --- | --- |
| 1.000 | 1.000 / 366.138 B | 25,49 / 29,35 / 53,61 ms | 31,57 / 33,57 ms | 10,866 (`cards_global`) |
| 10.000 | 10.000 / 3.710.693 B | 31,56 / 201,56 / 373,21 ms | 32,72 / 259,57 ms | 128,141 (`cards_global`) |
| 100.000 | 100.000 / 37.601.698 B | 31,55 / 2.009,44 / 4.323,52 ms | 31,64 / 3.067,83 ms | 1.578,641 (`cards_global`) |

### p95 caliente por endpoint (ms, 30 muestras)

| Endpoint | 1.000 | 10.000 | 100.000 |
| --- | --- | --- | --- |
| `/api/board/summary` | 9,326 | 69,454 | 757,016 |
| `cards` To Do | 9,508 | 89,285 | 1.295,500 |
| `cards` In Progress | 8,824 | 58,048 | 865,411 |
| `cards` Done | 5,688 | 67,557 | 649,591 |
| `cards` global (`limit=20`) | 10,866 | 128,141 | 1.578,641 |
| `history/tasks` todas | 8,101 | 67,552 | 716,139 |
| `history/tasks?scope=completed` | 5,819 | 58,222 | 647,208 |

### Bytes, memoria y navegador

| Escala | Bytes API entrada (summary+3 columnas, servidor) | Transferencia API en `/board` escritorio / móvil | Ratio frente al corpus (100k) | Peticiones totales / API (escritorio; móvil) | Peticiones corpus completo | Heap JS tras GC (MiB) | Nodos DOM | RSS pico servidor (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1.000 | 25.174 B (24,6 KiB) | 36.727 / 31.812 B | — | 26 / 21; 19 / 14 | 0 | 9,06 / 9,07 | 728 / 696 | 107,8 (caliente); 31,0 (frío) |
| 10.000 | 25.299 B (24,7 KiB) | 36.934 / 31.971 B | — | 26 / 21; 19 / 14 | 0 | 9,12 / 9,09 | 728 / 696 | 920,1 (caliente); 167,5 (frío) |
| 100.000 | 25.424 B (24,8 KiB) | 37.141 / 32.130 B | 0,0988 % / 0,0854 % | 26 / 21; 19 / 14 | 0 | 9,12 / 9,10 | 728 / 696 | 2.099,0 (caliente); 940,9 (frío) |

### Aperturas de Markdown (strace)

| Escala | Línea base arranque (watcher) | Frío: total / por petición | Caliente: total / por petición |
| --- | --- | --- | --- |
| 1.000 | 1.000 | 2.000 / 1.000 | 1.050 / 50 |
| 10.000 | 10.000 | 20.000 / 10.000 | 10.000 / 0 |
| 100.000 | 100.000 | 200.000 / 100.000 | 100.000 / 0 |

La primera petición fría construye la caché abriendo todas las tareas una
vez (1.000 / 10.000 / 100.000), lo esperado. En caliente las aperturas por
petición son **0** a 10.000 y 100.000; a 1.000 son 50 porque el directorio
`archive/tasks` tiene 50 entradas, por debajo de `CACHE_MIN_ENTRIES=64`
(`crates/hodei-boards-backlog/src/task/serialize.rs:49`), que usa la ruta
directa sin caché. Ese umbral es preexistente (HDB-359) y no es una
regresión de escala.

## Presupuestos declarados y veredicto

| Comprobación | Valor | Presupuesto | Resultado |
| --- | --- | --- | --- |
| Arranque frío: primera petición (caché vacía) | 2.009,436 ms | ≤ 20.000 ms | OK |
| Heap JS tras GC | 9,12 MiB | ≤ 32 MiB | OK |
| Nodos DOM del tablero | 728 | ≤ 4.000 | OK |
| Transferencia de datos API en `/board` (sin shell) | 36,3 KiB | ≤ 512 KiB | OK |
| Respuesta API de entrada del tablero | 24,8 KiB | ≤ 256 KiB | OK |
| Peticiones de corpus completo (`/api/tasks` o `/api/search`) | 0 | 0 | OK |
| Transferencia navegador vs corpus a 100.000 (escritorio) | 0,0988 % | ≤ 1 % | OK |
| Transferencia navegador vs corpus a 100.000 (móvil) | 0,0854 % | ≤ 1 % | OK |
| **p95 caliente (peor endpoint/escala)** | **1.578,641 ms** (100.000/`cards_global`) | ≤ 1.000 ms | **DESVIACIÓN** |
| **Pico RSS del servidor** | **2.099,0 MiB** | ≤ 1.024 MiB | **DESVIACIÓN** |

`allWithinBudget = false`: 8 de 10 comprobaciones pasan y 2 superan el
presupuesto declarado. Ambas se documentan como **desviación explícita con
causa raíz** conforme al AC3.

## AC2 — el tablero no descarga el corpus completo en segundo plano

Cumple en las tres escalas, verificable por bytes y peticiones:

- **0 peticiones** a `/api/tasks` o `/api/search` durante la carga de
  `/board` en escritorio y móvil, en las tres escalas.
- **Bytes API constantes**: 36.727 → 36.934 → 37.141 B en escritorio y
  31.812 → 31.971 → 32.130 B en móvil al crecer el corpus ×100; las
  respuestas de entrada del servidor son ~24,8 KiB (summary + 3 columnas
  de 20 tarjetas), 24 páginas/peticiones de `cards` de ~8 KiB.
- A escala máxima, los datos API son el **0,0988 %** (escritorio) y
  **0,0854 %** (móvil) del corpus de 37,6 MB.
- Las 21 peticiones API de escritorio (14 en móvil) son de configuración,
  resumen, cambios, milestones y las 3 columnas paginadas; los 39 nodos
  `[data-task-id]` del DOM (3 columnas) y el heap de ~9,1 MiB no crecen
  con el corpus.
- El shell estático de 8,42 MB (bundle JS/CSS) es constante e independiente
  del corpus; se excluye del presupuesto de datos y se reporta aparte.

## AC3 — desviaciones explícitas con causa raíz

### 1. p95 caliente: 1.578,6 ms en 100.000/`cards_global` frente a ≤ 1.000 ms

Causa raíz: **cada petición del tablero recorre y materializa el corpus
completo en el servidor**; la caché evita abrir Markdown, pero no evita
validar y decodificar todas las entradas ni construir un `Vec<Task>`
nuevo por petición:

- `read_board_cards` llama a `load_tasks_card_light(&project)` para
  todas las tareas activas aunque sirva 20 tarjetas
  (`crates/hodei-boards/src/interfaces/local_api/board_cards.rs:325`).
- `read_history_tasks` carga activas y/o archivadas completas
  (`board_cards.rs:367`).
- `read_board_summary` carga activas y archivadas en modo **Full**
  (con cuerpo incluido) en cada petición
  (`crates/hodei-boards/src/interfaces/local_api/board_summary.rs:158`).
- La carga recorre todas las entradas del directorio, hace `stat` de
  cada fichero y decodifica la caché de disco entera; todo eso es O(N)
  por petición (`crates/hodei-boards-backlog/src/task.rs:539`).

Consecuencia medida: el p95 crece ~lineal con la escala
(`cards_global`: 10,9 → 128,1 → 1.578,6 ms, ~10× por cada ×10 de corpus)
y el arranque frío también es O(N) (29 → 202 → 2.009 ms en el resumen).
No es una fuga: es coste por petición.

### 2. Pico RSS: 2.099,0 MiB frente a ≤ 1.024 MiB

Causa raíz: la misma materialización O(N) por petición. El pico se
alcanza en caliente a 100.000 tareas (RSS muestreado: 619 MiB tras las 4
entradas del tablero → 1.750 MiB tras el primer bucle p95 → estable en
~1.762 MiB; VmHWM 2.099 MiB), y crece con el corpus (107,8 → 920,1 →
2.099,0 MiB). El resumen carga las 100.000 tareas en modo Full (cuerpos
y checklist), mientras cards/history las cargan en CardLight; el pool de
lecturas conserva arenas asignadas entre peticiones. En frío el pico es
940,9 MiB porque aún no se han acumulado los ciclos de decodificación.

Ambas desviaciones son de **coste del servidor con corpus de 100.000
tareas**, no de transferencia al navegador (AC2 intacto). Para llevarlas
dentro de presupuesto haría falta trabajo de producto posterior: un
índice incremental compartido entre peticiones (o caché paginada por
directorio/estado) y que el resumen no use carga Full. No se cambian los
presupuestos a posteriori en esta entrega.

## No ejecutado (declarado NOT_RUN)

- Dispositivo móvil real y fluidez con rueda/táctil real: NOT_RUN; solo
  Chromium headless con viewport 390×844 y 1440×900.
- Firefox y Safari/WebKit: NOT_RUN; la sonda usa Chromium de Playwright.
- Modo hosted, PostgreSQL y Kubernetes: NOT_RUN; el binario medido es el
  `hodei-boards browser` local sin autenticación sobre filesystem.
- Concurrencia multi-cliente y escrituras concurrentes: NOT_RUN; la
  medición es un cliente secuencial en loopback.
- Backlog real del home repo y corpus con documentos/decisiones/claims:
  NOT_RUN por diseño (no se toca el backlog real; corpus sintético).
- Rebuild reproducible byte a byte del binario release: NOT_RUN; se midió
  el binario release construido con `--locked --offline` y su SHA-256.
- `cargo test --workspace`: NOT_RUN por disciplina de memoria; esta
  entrega no modifica código de producto (solo scripts de medición y
  evidencia).
- Pipeline completo de CI local y CI remoto: NOT_RUN.

## Reproducción

1. Generar el binario release con el comando de arriba (objetivo dedicado,
   `-j2`; se reutiliza la caché hardlink de dependencias).
2. Ejecutar el arnés con un `--work-dir` fuera del repo (por ejemplo
   `/var/tmp/hdb363-bench`); crea el corpus, lo mide y escribe el JSON.
   Sin `--reuse-corpus` genera el corpus de nuevo (determinista por
   posición); `--work-dir` puede borrarse después.
3. La sonda de navegador resuelve Playwright desde `PLAYWRIGHT_MODULE` o
   desde `~/.npm/_npx/*/node_modules/playwright`; si no hay Playwright ni
   Chromium, usar `--skip-browser` (queda NOT_RUN declarado) o
   `--skip-trace` para omitir strace.
4. Salida: `measurements.json` + código de salida 0 si todas las
   comprobaciones pasan, 1 si alguna desviación (aquí 1 por las dos
   desviaciones documentadas).

No se commitea ningún corpus ni caché: solo los scripts, este README y
`measurements.json`.
