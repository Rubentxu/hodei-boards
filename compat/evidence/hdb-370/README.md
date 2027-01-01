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

## Resultados

_Pendiente de medicion (antes/despues con el mismo metodo). Esta
seccion se completa tras ejecutar el arnes; los presupuestos de arriba
no cambian._
