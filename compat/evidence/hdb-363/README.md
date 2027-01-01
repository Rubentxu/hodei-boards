# HDB-363 — R11-G: regresión y coste a escala (1.000 / 10.000 / 100.000 tareas) en release

## Qué se mide

Coste real del servidor Rust `hodei-boards browser` compilado en **release**
sobre corpus sintéticos de 1.000, 10.000 y 100.000 tareas generados por
posición: arranque frío (caché vacía) y caliente por endpoint clave
(`/api/board/summary`, `/api/board/cards` por columna y global,
`/api/history/tasks` en ámbitos `all`, `completed` y `archived`), flujo de
entrada al tablero en bytes y peticiones frente al corpus completo,
p50/p95/max con 50 muestras secuenciales, aperturas de Markdown
(`strace` en ejecuciones dedicadas y `TaskCardLoadStats` en proceso),
RSS del servidor (`VmRSS`/`VmHWM` vía `/proc/<pid>/status`), y en el
navegador peticiones, transferencia API, heap JS tras GC y nodos DOM
(Chromium headless vía Playwright, 1440×900 y 390×844).

Evidencia cruda: [`measurements.json`](measurements.json) (esquema
`hodei-boards/hdb363-scale-evidence@1`, con las 50 muestras por endpoint),
[`load-stats.json`](load-stats.json) y
[`load-stats-hosted.json`](load-stats-hosted.json) del arnés en proceso.
Scripts: [`scripts/hdb363_scale_bench.py`](../../../scripts/hdb363_scale_bench.py),
[`scripts/hdb363_browser_probe.mjs`](../../../scripts/hdb363_browser_probe.mjs) y
[`crates/hodei-boards-backlog/tests/hdb363_load_stats.rs`](../../../crates/hodei-boards-backlog/tests/hdb363_load_stats.rs)
(`#[ignore]`: genera hasta 100.000 ficheros; nunca corre en CI normal).
Ningún corpus se commitea: se genera en `--work-dir` fuera del repo.

Esta es la **re-medición sobre la base integrada `adef6a79`** (toda la
cadena R11: 357–362 ya integrados). La medición anterior de esta misma
tarea (binario de `414bfbca770a`) queda sustituida por esta; el código de
producto medido no cambia entre ambas más allá de los fixes de superficie
de HDB-362, y las desviaciones son las mismas con causa raíz idéntica.

## Presupuestos (declarados antes de medir)

Fijados en `BUDGETS` de `scripts/hdb363_scale_bench.py` y commiteados
(`26412030`) **antes** de ejecutar la medición. Ninguno se relaja a
posteriori: los incumplimientos se reportan como desviación con causa
raíz (AC3).

| Comprobación | Presupuesto |
| --- | --- |
| p95 caliente, peor endpoint/escala | ≤ 1.000 ms |
| Frío: primera petición (construir la caché) | ≤ 20.000 ms |
| Pico RSS del servidor | ≤ 1.024 MiB |
| Heap JS tras GC | ≤ 32 MiB |
| Nodos DOM del tablero | ≤ 4.000 |
| Transferencia de datos API en `/board` (sin shell) | ≤ 512 KiB |
| Respuesta API de entrada (summary + 3 columnas) | ≤ 256 KiB |
| Peticiones de corpus completo, endpoint pelado (`/api/tasks`, `/api/search`) | 0 |
| Transferencia del navegador vs. corpus a 100.000 | ≤ 1 % |
| Crecimiento de RSS en reposo tras la entrada (3 s, 0 peticiones) | ≤ 10 % |

Derivación: al entrar en el tablero solo deben descargarse resumen y
primeras páginas visibles (bytes constantes frente al corpus); el
enriquecimiento debe crecer con la página, no con el corpus (aperturas
en caliente = 0 salvo misses y directorios bajo el umbral de caché de
64 entradas, y en hosted la desviación ya declarada en HDB-359);
el escaneo de claves sí puede ser O(N) acotado por el corpus.

## Comando exacto y entorno

Build release único, en serie `-j2`, objetivo Rust **privado del
worktree** y sin `sccache` (un primer intento con la config global —
target compartido + `sccache` — sirvió un artefacto ajeno y falló en
imports; con target privado y `RUSTC_WRAPPER=` el build es verde, sin
tocar producto):

```bash
cd .wt/hdb-363
free -h   # MemAvailable 56 GiB antes del build
CARGO_TARGET_DIR=$PWD/target RUSTC_WRAPPER= \
  cargo build --release -p hodei-boards --locked --offline -j2
# Finished release profile en 10m 11s
python3 scripts/hdb363_scale_bench.py \
  --binary $PWD/target/release/hodei-boards \
  --work-dir /tmp/muse-hdb363-bench \
  --out compat/evidence/hdb-363/measurements.json \
  --iterations 50
# 2027-01-01T01:36:04Z -> 01:43:57Z, servidor en puerto libre propio por
# ejecucion, apagado al terminar cada fase
CARGO_TARGET_DIR=$PWD/target RUSTC_WRAPPER= \
  HDB363_STATS_OUT=/tmp/muse-hdb363-load-stats.json \
  cargo test --release -p hodei-boards-backlog --test hdb363_load_stats \
  -j2 -- --ignored --nocapture
HDB363_SCALES=10000 HODEI_BOARDS_HOSTED_MODE=1 \
  HDB363_STATS_OUT=/tmp/muse-hdb363-load-stats-hosted.json \
  cargo test --release -p hodei-boards-backlog --test hdb363_load_stats \
  -j2 -- --ignored --nocapture
```

Binario medido: 41.248.088 bytes, SHA-256
`eb079536d1303bd580a9adf74d334a725266012bdce7eae48c4d28e0c5e4143a`,
`hodei-boards 0.1.0 (revision 26412030052c, profile release)` — revisión
del arnés; el código de producto es exactamente `adef6a79` (los commits
del arnés no tocan producto).

Entorno: Linux 7.3.9-ogc1.1.fc45.x86_64, Intel Xeon E5-2682 v4 @ 2,50 GHz,
64 CPU lógicas, 94,2 GiB de RAM, rustc 1.99.0, Python 3.15.3, Node
v25.9.0, Bun 1.3.13, Chromium headless 161 vía Playwright. `free -h`
antes de cada fase: MemAvailable entre 55 y 60 GiB en todas (nunca
cerca del umbral de pausa de 20 GiB).

## Supuestos declarados

- **Sintético, no el backlog real** (el del home no se toca). Corpus
  determinista por posición (la posición es la semilla): 55 % `To Do`,
  27 % `In Progress`, 7 % `Done` activas con `completed_at`, 5 %
  archivadas en `archive/tasks` con `completed_at` + `archived_at`,
  6 % legacy en `completed/` **sin ningún sello** (fecha Unknown).
  Títulos, etiquetas y responsables rotan por posición; 1 de cada 10
  tareas lleva un segundo criterio marcado (conteos de checklist).
  Claims: no incluidos. Documentos, decisiones y cuerpos largos
  reales no están representados: los números no extrapolan a ese coste.
- **Frío** = servidor recién arrancado con la caché de tarjetas vacía;
  **caliente** = re-arrancado con la caché poblada. Una muestra fría
  por endpoint (la entrada completa, en orden).
- **p95/p50/max** = nearest-rank sobre **50 muestras secuenciales**
  (un cliente, loopback) tras 2 de calentamiento por endpoint.
- **Aperturas**: `strace -f -e openat,open` en ejecuciones dedicadas,
  restando la línea base del watcher de arranque (espera a que el
  escaneo inicial complete; corregido en la medición anterior). La
  pasada en caliente incluye una **segunda página** por cursor. La
  última página no se recorre: cada página es O(N) en el servidor,
  recorrer el cursor hasta el final sería O(N²) por construcción.
- **AC2 en reposo**: tras la entrada en caliente el harness no emite
  ninguna petición y espera 3 s; el crecimiento de VmRSS en esa
  ventana es el presupuesto `idleRssGrowthPct`. La evidencia primaria
  es la lista de peticiones del navegador.
- **Referencia `/api/search`**: petición completa en ejecución
  separada tras medir el tablero; sus bytes/RSS no entran en los
  presupuestos del tablero. Solo contraste.
- **Bytes del navegador**: `transferSize` de Resource Timing con caché
  deshabilitada; datos `/api/*` separados del shell estático
  (~8,42 MB constantes de bundle JS/CSS, que no es corpus).
- **Hosted**: el binario local **no arranca** con
  `HODEI_BOARDS_HOSTED_MODE` (fail-closed,
  `crates/hodei-boards/src/cli.rs:1669`), así que no hay pasada hosted
  por HTTP; la desviación de HDB-359 se cuantifica en proceso con el
  arnés de load-stats sobre los loaders que usa el tablero.
- **Modo filtrado del tablero**: sigue diferido según HDB-360 y no se
  ejercita aquí; si el flujo de entrada lo tocara sería desviación
  conocida de 360, no fallo nuevo. No lo toca: la entrada medida es
  resumen + primera página por columna sin filtro.

## Tabla de mediciones

Corpus generado: 1.000 → 368.016 B en 0,107 s; 10.000 → 3.729.852 B en
0,949 s; 100.000 → 37.797.258 B en 10,616 s.

### Arranque frío y caliente (entrada: summary + 3 columnas × 20)

| Escala | Frío: ready / summary / total (ms) | Frío: bytes entrada | Caliente: ready / total (ms) | RSS pico frío / caliente (MiB) |
| --- | --- | --- | --- | --- |
| 1.000 | 36,54 / 21,94 / 43,05 | 25.237 | 31,74 / 35,13 | 36,7 / 106,5 |
| 10.000 | 32,41 / 157,52 / 311,70 | 25.362 | 31,65 / 250,90 | 165,2 / 863,8 |
| 100.000 | 31,79 / 1.974,68 / 4.091,19 | 25.487 | 31,87 / 2.915,40 | 937,7 / 1.989,5 |

### p95 caliente por endpoint (ms, 50 muestras secuenciales)

| Endpoint | 1.000 | 10.000 | 100.000 |
| --- | --- | --- | --- |
| `/api/board/summary` | 10,724 | 88,623 | 779,952 |
| `cards` To Do | 8,726 | 83,997 | 908,228 |
| `cards` In Progress | 6,832 | 63,008 | 777,097 |
| `cards` Done | 5,801 | 55,238 | 643,707 |
| `cards` global (`limit=20`) | 10,500 | 145,537 | **1.518,611** |
| `history/tasks` todas | 11,180 | 109,751 | 864,554 |
| `history/tasks?scope=completed` | 17,623 | 74,041 | 606,403 |
| `history/tasks?scope=archived` | 15,052 | 13,425 | 129,881 |

`cards_global` en detalle (p50/p95/max): 1.000 → 9,185/10,500/14,447 ms;
10.000 → 105,261/145,537/157,327 ms; 100.000 → 1.367,193/1.518,611/1.553,057 ms.
Todas las muestras p50/max por endpoint están en `measurements.json`.
Nota: `scope=archived` es barato a escala porque solo carga
`archive/tasks` + `completed/` (11 % del corpus); `completed` carga las
activas completas.

### Bytes, memoria y navegador

| Escala | Entrada API (summary+3 col.) | `/api/search` completo (ref.) | API en `/board` escritorio / móvil | Ratio vs. corpus (100k) | Peticiones corpus completo (endpoint pelado) | Heap JS (MiB) | Nodos DOM | RSS en reposo 3 s |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1.000 | 25.237 B | 1.147.830 B (65 ms) | 36.807 / 31.883 B | — | 0 | 9,07 / 9,06 | 728 / 696 | +0,90 % |
| 10.000 | 25.362 B | 11.596.265 B (773 ms) | 37.014 / 32.042 B | — | 0 | 9,08 / 9,09 | 728 / 696 | +2,08 % |
| 100.000 | 25.487 B | 117.146.080 B (7.197 ms, ejecución aparte) | 37.221 / 32.201 B | 0,0985 % / 0,0852 % | 0 | 9,12 / 9,09 | 728 / 696 | +0,97 % |

La entrada al tablero es constante (~25 KB) mientras el corpus crece
×100 y la respuesta completa de búsqueda crece hasta 117 MB: la entrada
descarga ≈0,022 % del corpus a 100.000 (razón entrada/search).

Nota de varianza: los bytes de entrada varían ligeramente entre
corridas (en la re-ejecución independiente se observó +2,9 %,
+240 B por respuesta `cards`); los cuerpos no se guardan en la
evidencia, así que las cifras deben leerse como orden de magnitud
constante, no byte-exactas.

### Aperturas y escaneos

`strace` (línea base = watcher de arranque; incluye segunda página en
la pasada caliente):

| Escala | Base arranque | Frío: por petición | Caliente: por petición |
| --- | --- | --- | --- |
| 1.000 | 940 | 1.000 | 110 |
| 10.000 | 9.400 | 10.000 | 0 |
| 100.000 | 94.000 | 100.000 | 0 |

En proceso (`TaskCardLoadStats`, loaders `load_tasks_card_light` +
`load_archived_tasks_card_light`; ver `load-stats.json`):

| Escala | Escaneadas (frío/caliente) | Aperturas frío | Aperturas caliente (×2) | Hits caliente | ms frío / caliente |
| --- | --- | --- | --- | --- | --- |
| 1.000 | 1.000 / 1.000 | 1.000 | 110 | 890 | 16,5 / 7,6 |
| 10.000 | 10.000 / 10.000 | 10.000 | 0 | 10.000 | 155,6 / 37,3 |
| 100.000 | 100.000 / 100.000 | 100.000 | 0 | 100.000 | 1.573,6 / 477,2 |

Lectura: el **escaneo de claves** (`entries_scanned`, `stat` y
decodificación de la caché) crece con el corpus, pero las
**aperturas** de Markdown en caliente no crecen con la página ni con
el corpus: 0 a 10.000/100.000, y 110 a 1.000 por los directorios
`archive/tasks` (50) y `completed/` (60) bajo `CACHE_MIN_ENTRIES=64`
(`crates/hodei-boards-backlog/src/task/serialize.rs:49`), ruta directa
sin caché preexistente de HDB-359. La segunda página por cursor suma
0 aperturas en caliente a 10.000/100.000 (el total trazado iguala la
línea base pese a 5 peticiones).

**Hosted a 10.000** (`load-stats-hosted.json`, caché en disco
deshabilitada): aperturas **10.000 en frío y en cada carga caliente**
(73,3 / 98,5 / 94,7 ms), hits 0. Es la desviación ya declarada en
HDB-359: sin caché, cada petición del tablero abre el frontmatter de
todo el corpus; no es una regresión nueva de esta medición.

## Veredicto por presupuesto

11 de 13 comprobaciones dentro de presupuesto (las 3 de reposo cuentan
por escala). Dos desviaciones, sin relajar presupuestos:

| Comprobación | Valor | Presupuesto | Resultado |
| --- | --- | --- | --- |
| p95 caliente peor (100.000/`cards_global`) | 1.518,611 ms | ≤ 1.000 ms | **DESVIACIÓN** |
| Pico RSS del servidor (100.000, caliente) | 1.989,5 MiB | ≤ 1.024 MiB | **DESVIACIÓN** |
| Resto (frío 1.974,678 ms; heap 9,12 MiB; DOM 728; API `/board` 36,3 KiB; entrada 24,9 KiB; corpus-completo 0; ratios 0,0985 %/0,0852 %; reposo ≤ 2,08 %) | — | — | OK |

`allWithinBudget = false` en `measurements.json` (exit 1 del arnés),
exactamente por esas dos comprobaciones.

### Causa raíz (medida, no conjeturada)

La misma de la medición anterior, confirmada sobre `adef6a79`: **cada
petición del tablero materializa el corpus completo en el servidor**;
la caché elimina las aperturas, pero no el escaneo O(N) ni la
decodificación por petición:

- `read_board_cards` carga todas las activas en CardLight
  (`crates/hodei-boards/src/interfaces/local_api/board_cards.rs:322`)
  aunque sirva 20 tarjetas.
- `read_history_tasks` carga activas y/o archivadas completas
  (`board_cards.rs:370` y `:377`).
- `read_board_summary` carga las activas en modo **Full** con cuerpos
  (`crates/hodei-boards/src/interfaces/local_api/board_summary.rs:158`).
- La carga lista todas las entradas, hace `stat` de cada una y
  decodifica la caché entera por petición
  (`crates/hodei-boards-backlog/src/task.rs:519` y `:568`).

Consecuencia medida: p95 ~lineal con la escala
(`cards_global` 10,5 → 145,5 → 1.518,6 ms) y RSS pico creciente con el
corpus (106,5 → 863,8 → 1.989,5 MiB en caliente). No es una fuga ni
descarga al navegador (AC2 intacto, abajo). Llevarlo dentro de
presupuesto exige trabajo de producto posterior (índice incremental
compartido o caché paginada por directorio/estado, y resumen sin carga
Full): fuera del alcance de esta tarea de medición, que no cambia
comportamiento de producto.

## AC2 — sin descarga del corpus en segundo plano

Cumple en las tres escalas, por tres vías independientes:

1. **Navegador**: cero peticiones a `/api/tasks` ni `/api/search`
   (endpoint pelado) en escritorio y móvil a 1.000/10.000/100.000;
   la única petición de la familia es
   `/api/tasks/changes?actor=local` (polling de cambios, 114 B),
   visible en la lista de peticiones del JSON (excluida del conteo
   por la regex `^/api/(tasks|search)(\?|$)` del probe);
   transferencia de datos API constante
   (36.807 → 37.221 B escritorio), 0,0985 % del corpus a 100.000;
   26 peticiones totales (21 API) constantes; DOM y heap constantes.
2. **Servidor en reposo**: tras la entrada, 0 peticiones del harness y
   3 s de espera → crecimiento de VmRSS ≤ 2,08 % (presupuesto 10 %).
3. **Contraste**: la entrada completa son ~25 KB frente a 117 MB de
   `/api/search` a 100.000 (ejecución aparte).

## No ejecutado (NOT_RUN)

- Idle largo en segundo plano (minutos): NOT_RUN. El probe de
  navegador llega solo a `networkidle` + 750 ms y el reposo medido
  en servidor es de 3 s sin peticiones; lo demostrado es la entrada
  y el corto plazo, no el idle prolongado.
- Última página por cursor a 100.000: NOT_RUN por construcción O(N²)
  (cada página carga el corpus). Segunda página sí medida: 0
  aperturas extra en caliente a 10.000/100.000.
- Pasada hosted por HTTP: NOT_RUN (el binario local no arranca en
  hosted, fail-closed); cuantificada en proceso a 10.000 (arriba).
- Dispositivo móvil real, Firefox/Safari, fluidez táctil/rueda real:
  NOT_RUN; solo Chromium headless 1440×900 y 390×844.
- Concurrencia multi-cliente y escrituras concurrentes: NOT_RUN
  (un cliente secuencial).
- Backlog real, corpus con documentos/decisiones/claims: NOT_RUN por
  diseño.
- Rebuild byte a byte del binario y `cargo test --workspace`: NOT_RUN
  por disciplina de memoria; esta entrega no cambia producto (arnés
  de medición + evidencia, y un test `#[ignore]` nuevo).

## Reproducción

1. `free -h` (MemAvailable ≥ 20 GiB, si no, pausa).
2. Build release con el comando de arriba (target privado, `-j2`).
3. `python3 scripts/hdb363_scale_bench.py --binary … --work-dir /tmp/… --out … --iterations 50`
   (sin `--reuse-corpus` regenera el corpus determinista; `--skip-browser`
   / `--skip-trace` dejan NOT_RUN declarado). Exit 1 si alguna
   desviación (aquí: 1, por p95 y RSS). El veredicto completo exige
   las tres escalas (1.000/10.000/100.000): con `--scales 10000` a
   solas, `evaluate()` aplica el ratio navegador/corpus contra la
   mayor escala incluida (10.000) y puede salir exit 1 por esa causa
   (1,0142 % > 1 % observado) aunque el presupuesto está definido
   frente al corpus a 100.000; una corrida parcial puede fallar por
   esta razón, distinta de las dos desviaciones declaradas arriba.
4. Arnés en proceso: el `cargo test --release … --ignored` de arriba
   (local y hosted). Salida JSON en `HDB363_STATS_OUT`.

Logs de la ejecución que produjo esta evidencia:
`/tmp/muse-hdb363-build2.log`, `/tmp/muse-hdb363-bench2.log`,
`/tmp/muse-hdb363-loadstats.log`, `/tmp/muse-hdb363-loadstats-hosted.log`.
