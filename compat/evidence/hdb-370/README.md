# HDB-370 — R12-PERF: indice incremental y presupuesto observable (100.000 tareas)

## Presupuestos (fijados antes de medir, no se mueven despues)

Fijados en `BUDGETS` de `scripts/hdb370_scale_bench.py` y commiteados
antes de ejecutar ninguna medicion de esta tarea. Derivan verbatim del
AC1 de HDB-370; los de navegador/entrada/reposo se heredan sin cambios
de HDB-363 como guardas de regresion.

| Comprobacion | Presupuesto (escala <= 100.000) |
| --- | --- |
| p95 caliente, peor endpoint del tablero | <= 250 ms |
| Arranque frio: ready del servidor | <= 5.000 ms |
| Arranque frio: entrada completa (summary + 3 columnas) | <= 5.000 ms |
| Pico RSS del servidor | <= 512 MiB |
| Aperturas de Markdown por peticion caliente (strace) | 0 |
| Heap JS tras GC | <= 32 MiB |
| Nodos DOM del tablero | <= 4.000 |
| Transferencia de datos API en `/board` (sin shell) | <= 512 KiB |
| Respuesta API de entrada (summary + 3 columnas) | <= 256 KiB |
| Peticiones de corpus completo, endpoint pelado | 0 |
| Transferencia del navegador vs. corpus a 100.000 | <= 1 % |
| Crecimiento de RSS en reposo tras la entrada (3 s) | <= 10 % |

Degradacion acotada y declarada a 300.000 tareas (fijada tambien antes
de medir; solo se evalua si se ejecuta la escala opcional): p95
caliente <= 1.500 ms, pico RSS <= 2.048 MiB, entrada en frio
<= 20.000 ms. Por encima del tope de corpus del producto la peticion
responde con un error tipado de presupuesto y `Retry-After` (AC3),
nunca con un escaneo sin limite.

## Metodo

Mismo metodo que HDB-363 (ver `../hdb-363/README.md`): corpus sintetico
determinista por posicion fuera del repo, binario release, 50 muestras
secuenciales tras 2 de calentamiento, aperturas con `strace` en
ejecuciones dedicadas restando la linea base del watcher. El arnes de
esta tarea es `scripts/hdb370_scale_bench.py` (derivado del de 363) y
anade: ventanas solapadas y de calendario/filtros (`history_window`,
`history_q`, `history_assignee`, `history_unknown`), recorridos por
cursor con conteo de duplicados (AC5) y un scrape de `/api/metrics`
tras los bucles calientes (AC4). La evidencia de HDB-363 no se
reescribe; los JSON historicos quedan intactos.

## Resultados antes/despues (mismo metodo)

"Antes": binario release del codigo base (`0421b8bc`) a 100.000
tareas, `--skip-browser` (navegador NOT_RUN en el antes; la evidencia
de navegador de HDB-363 sobre el mismo codigo de producto sigue en
`../hdb-363/`). "Despues": binario release del codigo de esta tarea
(HEAD de la rama al medir), 10.000 y 100.000, con navegador y strace.
JSON completos: `measurements-before.json` y `measurements.json` en
esta carpeta.

### AC1 — limites a 100.000 tareas

| Medida (100.000) | Antes | Despues | Presupuesto |
| --- | --- | --- | --- |
| p95 caliente peor endpoint | 1.560,6 ms (cards_global) | 173,4 ms (cards_doing) | <= 250 ms |
| p95 summary | 757,1 ms | 141,7 ms | <= 250 ms |
| p95 cards_todo | 906,1 ms | 166,9 ms | <= 250 ms |
| p95 cards_doing | 722,2 ms | 173,4 ms | <= 250 ms |
| p95 cards_done | 625,5 ms | 144,6 ms | <= 250 ms |
| p95 history_all | 758,0 ms | 164,8 ms | <= 250 ms |
| p95 history_completed | 620,0 ms | 159,4 ms | <= 250 ms |
| p95 history_archived | 132,5 ms | 142,9 ms | <= 250 ms |
| Entrada en frio completa | 3.955,8 ms | 4.264,6 ms | <= 5.000 ms |
| Pico RSS servidor (caliente) | 1.982,5 MiB | 451,8 MiB | <= 512 MiB |
| Aperturas Markdown por peticion caliente | 0 (con cache de disco) | 0 (strace, delta <= 0) | 0 |

Veredicto del arnes sobre el despues: las 14 comprobaciones en
presupuesto (`allWithinBudget: true`, exit 0). A 10.000 el peor p95
es 40,4 ms y el pico RSS 82,2 MiB. El coste que queda por peticion
caliente es la validacion de sellos (listado + stat paralelo de
pool persistente + huella de corpus) mas la pagina; el nucleo ya no
decodifica, ordena ni carga cuerpos por peticion. En frio la entrada
paga un unico build del indice (aperturas strace en frio: 100.000,
una por fichero) y despues sirve todo desde el snapshot.

A 300.000: **NOT_RUN** (escala opcional declarada). La degradacion
acotada declarada antes de medir sigue fijada arriba (p95 <= 1.500
ms, RSS <= 2.048 MiB, frio <= 20.000 ms); el codigo la sostiene por
diseno — la validacion es lineal en el corpus y el presupuesto de
latencia en caliente escala por bloques de 100.000 (750 ms a
300.000), de modo que el corpus se sirve degradado y acotado, y por
encima del tope de 300.000 ficheros responde el error tipado de
presupuesto (AC3) en vez de escanear sin limite. Ninguna cifra de
300.000 se afirma sin medicion.

### AC5 — ventanas y recorridos por cursor

Antes (100.000): walk To Do topado a 200 paginas (4.000 items, 0
duplicados, 171,3 s de pared — cada pagina pagaba el escaneo
completo); walk de archivadas completo (550 paginas, 11.000 items,
0 duplicados, 73,4 s). Despues (100.000): mismo walk topado (200
paginas, 4.000 items, 0 duplicados, 31,0 s) y archivadas completo
(550 paginas, 11.000 items, 0 duplicados, 76,1 s: la pared manda la
validacion por pagina, no el nucleo); a 10.000 ambos walks se
completan (275 + 55 paginas, 0 duplicados). Ventanas calientes a
100.000: `history_window` 159,7 ms, `history_q` 159,5 ms,
`history_assignee` 168,8 ms, `history_unknown` 161,8 ms (tabla AC1).
Ningun recorrido duplica tarjetas: el cursor v3 pagina sobre el
orden materializado del snapshot, sin recomputar universos.

### AC4 — metricas observables

Antes: `GET /api/metrics` devolvia 404 para la ruta `/api/...` y
ninguna serie del tablero existia; `doctor` no tenia `--metrics`.
Despues: `/metrics` y `/api/metrics` exponen p50/p95 por endpoint
del tablero, `hodei_boards_corpus_entries`, generacion del indice,
aciertos de indice, rebuilds, aciertos/fallos de cache
(escaneados/aperturas), RSS del proceso y el tope de corpus
declarado — solo numeros. El scrape del arnes a 100.000 lee p95
summary 146,2 ms / cards 163,4 ms / history 142,6 ms y corpus
100.000, coherentes con los bucles p95 del propio arnes (mismo
orden de magnitud; la serie usa muestras de handler, el arnes mide
HTTP extremo a extremo). `doctor --metrics` mide en proceso el
build en frio y serves calientes cronometrados sobre el mismo
indice, con salida 1 si el corpus o un p95 superan el presupuesto
declarado.

### AC2/AC3 — frescura y degradacion

Cubiertos por la suite nueva (`board_index` + presupuestos en
`board_cards`/`board_summary` + `doctor_metrics`): edicion humana
reflejada en la siguiente lectura reparseando solo el fichero
movido, alta/baja reflejadas, regeneracion tras borrar la cache de
disco, equivalencia byte a byte (ids, cursores v3, revisiones) entre
la ruta indexada y el nucleo de carga, y errores tipados de
presupuesto (503 + `Retry-After`) sin contenido de tareas. Detalle de
diseno en el rustdoc de `board_index.rs`.
