# HDB-21 (PERF-01) — Medición y optimización de recorridos críticos

Evidencia de la tarea `[Boards][PERF-01] Medir y acelerar los recorridos
críticos sin cambiar su contrato`. Este directorio guarda el generador del
corpus, el manifiesto con digests, los runners reproducibles y los reportes
de medición. El corpus (1k/10k/100k) no se commitea: se regenera fuera del
árbol con el generador versionado.

## Corpus

- Generador: `generate_corpus.py` (semilla fija `20261217`, sin datos
  personales; la tarea *i* de un corpus menor es byte-idéntica a la del
  mayor).
- Manifiesto: `corpus-manifest.json` (tamaño, bytes, SHA-256 de config y de
  corpus por tamaño; el digest de corpus es el SHA-256 de las líneas
  ordenadas `<sha256-fichero>  backlog/tasks/<nombre>`).
- El corpus de 10k quedó fijado antes de optimizar y no cambió después.

Regeneración fuera del árbol:

```sh
python3 compat/evidence/hdb-21/generate_corpus.py \
  --out-root <dir-fuera-del-arbol> --sizes 1000,10000,100000 \
  --manifest-out /tmp/corpus-manifest.json
```

## Protocolo de medición

Runner: `run_perf.py`. Mide el proceso CLI completo (spawn hasta salida e
ingesta total de stdout), nunca microbenchmarks. Afinidad a 4 CPU con
`sched_setaffinity` heredada por los hijos (`--cpus 0,1,2,3`), 5 warmups
descartados y 30 repeticiones; p50/p95 por rango más cercano; RSS pico con
`/usr/bin/time -v` en repeticiones separadas. La primera corrida de cada
comando se reporta como `cold_first_ms` (caché de páginas del SO sin purgar:
no hay privilegio para `drop_caches`; queda declarado en cada reporte).

Desviación declarada frente al perfil de referencia de AC3 (4 vCPU, 8 GiB
RAM, SSD local): el host de medición tiene 64 vCPU y 96 GiB; se fijó la
afinidad a 4 CPU, pero la RAM no se limitó a 8 GiB de forma dura. El corpus
reside en SSD local (btrfs). Ningún umbral, percentil, corpus ni salida se
alteró para obtener un PASS.

Separación de fases: con `HDB21_TIMING=1` el binario imprime en stderr
líneas `hdb21-timing phase=... elapsed_ms=... read_ms=... parse_ms=...`
(arranque de proyecto, carga con split lectura/parseo, selección/consulta y
renderizado/serialización). Sin esa variable el binario no temporiza ni
emite nada: es instrumentación de diagnóstico inerte por defecto.

## Comparación semántica (AC2)

Runner: `compare_semantics.py`. Ejecuta los mismos comandos con el oráculo
fijado y con el candidato sobre dos copias byte-idénticas del corpus de 10k
y compara códigos de salida, stderr y stdout campo a campo (JSON parseado,
flotantes con tolerancia 1e-9; texto exacto tras normalizar la raíz del
corpus), con comprobación explícita del orden de ids (ranking).

## Resultados

Perfil real de medición (desviación declarada): host de 64 vCPU / 96 GiB
con afinidad fijada a 4 CPU (`--cpus 0,1,2,3`, heredada por los hijos), RAM
sin límite duro de 8 GiB, corpus en SSD local (btrfs), caché de páginas
caliente tras la generación, carga del host 8–14 durante las corridas.
30 repeticiones tras 5 warmups descartados; percentil por rango más
cercano. Revisión base `0655495` (binario `hodei-boards-base-0655495`,
SHA-256 en `base-10k.json`); oráculo `backlog-oracle-236629be`
(Backlog.md@236629be, binario Bun compilado del snapshot).

| Recorrido (10k) | Base p50/p95 | Optimizado p50/p95 | RSS pico base→opt |
| --- | --- | --- | --- |
| startup (`--version`) | 2,3 / 2,5 ms | 1,4 / 2,0 ms | 3,6→3,6 MiB |
| `task view --plain` | 628,8 / 762,6 ms | 308,4 / 392,2 ms | 36,6→40,6 MiB |
| `task view --json` | 621,7 / 667,6 ms | 255,8 / 363,9 ms | 36,6→40,6 MiB |
| `task list --count` | 788,4 / 969,4 ms | 385,2 / 503,2 ms | 80,8→88,3 MiB |
| `task list --plain` | 839,5 / 999,1 ms | 413,2 / 517,5 ms | 80,4→88,8 MiB |
| `task list --json` | 8823,2 / 9602,8 ms | 421,8 / 507,0 ms | 93,8→94,0 MiB |
| `search portal --plain` | 988,3 / 1087,5 ms | 576,2 / 673,8 ms | 55,9→57,3 MiB |

Fases (última repetición con `HDB21_TIMING=1`, `phases-base.json` /
`phases-opt.json`; en paralelo, read/parse son ms de trabajador sumados):
vista base carga 576 ms (lectura 106 + parseo 410) y render 12 ms; lista
base carga ~590 ms, selección ~170 ms extra y render JSON 7774 ms. Tras
optimizar: carga en pared ~210–228 ms, selección+render JSON ~135 ms
(render 61–74 ms, ×104 menos). Cold start (`cold_first_ms` en los JSON):
primera corrida tras generar el corpus, con la caché de páginas caliente
por la propia generación (sin purgar; declarado): valores del orden del
p50 en ambos candidatos (p. ej. lista JSON base 8654 ms → optimizado
541 ms).

Cuello optimizado (único, el mayor coste demostrado): los recorridos de
lectura re-escaneaban el corpus completo por tarea —la preparación de cada
tarea de la lista JSON buscaba cada dependencia escaneando las 10k tareas
(7774 ms de 8800 ms) — y parseaban 10k Markdown en secuencial (~410–480 ms
CPU). Cambios acotados al recorrido de lectura:

- `ReadinessIndex` (hash por cuerpo numérico y forma normalizada, con
  confirmación exacta `task_ids_equal` por candidato) usado en lote por
  `render_task_list_json`, en el filtro `--ready` y en el JSON de búsqueda.
  Equivalencia exacta demostrada por construcción, test unitario con ids
  tramposos y salidas byte-idénticas base↔optimizado↔oráculo.
- `read_task_dir` paralelo con trabajadores acotados por sitio
  (`min(parallelism con afinidad, 8)` por sitio; directorios <64 ficheros en
  secuencial), orden y primer error IO preservados por construcción. Si
  los sitios se solapan en la ruta caliente (decode+stat), el agregado
  puede llegar a 10 hilos bajo el pin de 4 CPU (techo teórico 18 sin pin).
- `split_comment` sin vector intermedio y rangos de prioridad
  precomputados en `sort_tasks` (mismos valores, mismo orden estable).

Sin Fuse→Tantivy/embeddings: el ranking Fuse no se tocó.

Comparación semántica: oráculo vs optimizado 14/14 PASS
(`semantics-oracle-vs-opt.json`, copias byte-idénticas del 10k, JSON
profundo, orden de ids y códigos de salida iguales; stdout del mismo
tamaño en los 14 comandos) y base vs optimizado 7/7 PASS. Nota de captura:
el oráculo Bun trunca la búsqueda en texto a 64 KiB exactos cuando stdout
es una tubería (observado 3/3); por fichero la salida es completa y
byte-idéntica a la del candidato; el runner captura por fichero.

Caso incremental (`incremental.json`, corpus 1k + `strace`): tras mutar un
fichero, ver otra tarea devuelve contenido intacto en ambos binarios, ver
la mutada devuelve el título nuevo (frescura exacta: no se introdujo caché
persistente) y las aperturas de Markdown no cambian (1000/1000 antes y
después en base y optimizado). La carga completa por invocación sigue
existiendo —es el hueco de la puerta de vista—, pero la optimización no
añade ni una lectura respecto a la base.

100k exploratorio (3 repeticiones, 1 warmup; sin SLA ni multiplicadores
universales): optimizado vista p50 2561 ms (RSS 355 MiB), lista count
3918 ms, lista JSON 4538 ms (RSS 804 MiB); base vista 6344 ms y lista
count 8752 ms. La lista JSON base sobre 100k quedó NOT_RUN (cuadrática:
del orden de 100× el render de 10k por repetición; omitida y declarada).

Diagnóstico rust-anything (`rust-anything-diagnosis.json`): `bench` sin
puente Node para Boards → `not_bridged` (exit 2); `profile --lang ts`
sobre el oráculo Bun compilado → «no CPU profile was written: is the
workload a node process?» (exit 2). Ambos NOT_RUN por incompatibilidad de
runtime: ningún p95 se acredita con esas herramientas; la puerta se midió
solo con el proceso completo (`run_perf.py`). Distinción de runtime:
arranque del oráculo `--version` p50 133 ms / 95 MiB (Bun) frente a
1,4 ms / 3,6 MiB del candidato nativo (`oracle-startup.json`). El demo
Fuse de rust-anything usa `rayon.par_iter` (todos los núcleos,
`port.rs:784,805`): esa política NO se importó; los trabajadores propios
son hilos std con tope por sitio `min(parallelism con afinidad, 8)`. En la
ruta caliente los sitios pueden solaparse (decode+stat): la verificación
independiente observó hasta 10 hilos agregados bajo pin de 4 CPU
(principal + coordinador de decode + 4 de decode + 4 de stat) y el techo
agregado teórico sin pin es 18, no 64. Sigue acotado, sin paralelismo
all-cores ni rayon.

## Continuación: caché reconstruible y vista ligera

La primera entrega dejó AC3 en FAIL por la carga completa por invocación.
Esta continuación añade un índice/caché de lectura reconstruible fuera del
árbol canónico y una vía ligera para `task view`, sin tocar corpus
(digest 10k verificado intacto tras medir: `959138f0…cdf5`), umbrales,
percentil ni protocolo. Revisión base de esta continuación: `c895554`
(binario guardado y usado como referencia byte a byte); candidato:
`cont-10k.json` (SHA-256 del binario en el propio JSON).

Diseño de la caché:

- **Ubicación.** Un fichero binario por directorio de tareas
  (`tasks-<fnv1a(ruta-del-directorio)>-v1.bin`), siempre fuera de
  `backlog/tasks`: `$HODEI_BOARDS_CACHE_DIR` si está definida; en su
  defecto `$XDG_CACHE_HOME/hodei-boards` o `~/.cache/hodei-boards`.
  `HODEI_BOARDS_NO_CACHE=1` la desactiva. Si no se puede escribir, el CLI
  degrada en silencio a la lectura directa actual. En estas mediciones se
  usó `HODEI_BOARDS_CACHE_DIR=lab/perf/hdb21/cache-cont` porque el sandbox
  no permite escribir en el `$HOME` real (declarado).
- **Manifiesto.** Cabecera con la ruta del directorio (una colisión de hash
  nunca sirve tareas de otro proyecto), tabla de offsets por entrada y
  permutación en orden de id; por fichero: nombre, sello (tamaño, mtime en
  s+ns, inodo, modo) y el parseo completo (o el «skip» del lector directo).
- **Invalidación.** Cada carga hace `stat` de todos los ficheros (en
  paralelo acotado por sitio, `min(parallelism con afinidad, 8)`
  trabajadores por sitio) y reparsea solo lo que
  cambió; altas, bajas y renombres se detectan por nombre. Límite
  declarado: un cambio de contenido que preserve tamaño, mtime en ns,
  inodo y modo a la vez no se detecta hasta borrar la caché o desactivarla
  (`HODEI_BOARDS_NO_CACHE=1`); en ese caso adverso es posible una lectura
  vieja en `list`, `search` y dependencias.
- **Concurrencia.** Escritura a un temporal único por proceso en el
  directorio de caché y publicación con `rename` atómico: un lector ve
  siempre un fichero completo (viejo o nuevo) y dos escritores nunca
  entrelazan bytes (gana el último rename). Decodificación y `stat`
  también van en paralelo acotado por sitio y se solapan con el listado del
  directorio (hasta 10 hilos agregados observados bajo el pin de 4 CPU y
  techo agregado teórico de 18 sin pin). Corrupción, borrado o ausencia
  reconstruyen en silencio.
- **Vista ligera.** `task view` carga las demás tareas solo con los
  campos que sus renderizadores leen de terceros (id, título, estado,
  dependencias, padre, subtareas, ruta, archivado), saltando el resto sin
  asignar, y reparsea completa la tarea vista desde su fichero. La vía
  ligera nunca reescribe la caché desde hits ligeros: solo la construye
  desde cero con parseos completos. El orden por id se calcula con la
  clave numérica una sola vez por tarea (equivalente a
  `compare_task_ids`, con test de equivalencia); con la caché totalmente
  caliente se aplica la permutación guardada sin reordenar. Al salir con
  éxito, `task view` olvida el grafo de tareas en vez de liberarlo
  (el SO reclama la memoria al terminar el proceso).

Caché caliente, definida: segunda invocación en adelante tras construir
la caché (el `cold_first_ms` de `view_plain` en `cont-10k.json`, 295,4 ms,
es la corrida que la construye con la caché de páginas caliente; declarado
sin purgar). Mismo protocolo: proceso completo, afinidad 4 CPU, 30 reps,
5 warmups. Carga del host al inicio de la corrida de esta continuación:
5,1 / 9,3 / 10,8 (antes/después en el JSON).

| Recorrido (10k) | `c895554` p50/p95 | Continuación p50/p95 | RSS pico `c895554`→cont. |
| --- | --- | --- | --- |
| startup (`--version`) | 1,4 / 2,0 ms | 1,4 / 1,4 ms | 3,6→3,1 MiB |
| `task view --plain` | 308,4 / 392,2 ms | 74,7 / 83,1 ms | 40,6→41,3 MiB |
| `task view --json` | 255,8 / 363,9 ms | 74,3 / 94,5 ms | 40,6→42,1 MiB |
| `task list --count` | 385,2 / 503,2 ms | 179,7 / 195,2 ms | 88,3→88,7 MiB |
| `task list --plain` | 413,2 / 517,5 ms | 211,6 / 235,7 ms | 88,8→88,6 MiB |
| `task list --json` | 421,8 / 507,0 ms | 245,9 / 275,2 ms | 93,8→95,6 MiB |
| `search portal --plain` | 576,2 / 673,8 ms | 421,6 / 431,9 ms | 57,3→57,4 MiB |

Fases en caliente (`phases-cont.json`, `HDB21_TIMING=1`): la carga de la
vista tarda 57–64 ms de pared (resolución contra la caché 17–21 ms;
`read_ms`/`parse_ms` 0 en hits) y el render 11–12 ms. La construcción en
frío de la caché (primera invocación) cuesta 295,4 ms de `view_plain`
(`cold_first_ms`), del orden de la carga directa optimizada anterior.

Semántica: base `c895554` vs candidato 14/14 PASS
(`semantics-base-vs-cont.json`, diffs=0 en los 14 comandos: view/list/
search en texto y JSON) y oráculo vs candidato 14/14 PASS
(`semantics-oracle-vs-cont.json`). Cualquier diferencia habría sido un
FAIL propio declarado; no hay ninguna.

Caso incremental actualizado (`incremental-cont.json`, corpus 1k +
`strace`, con una invocación previa de calentamiento): en la base,
`task view` abre 1000 ficheros Markdown también en caliente; en el
candidato abre 1 en caliente (el reparseo de la tarea vista) y 2 tras
mutar una tarea (el fichero cambiado + la vista), ve el título mutado al
momento y la tarea hermana intacta. Tests de contrato nuevos en las
suites existentes: frescura/alta/baja/renombre/corrupción/borrado,
concurrencia de escritores, ida y vuelta del formato con rechazo de
corrupciones, equivalencia del orden por id, e integración CLI (crear y
editar con la caché caliente y verificar la lectura posterior, y que la
caché nunca vive dentro de `backlog/tasks`). Suite completa del workspace
en verde y `cargo fmt --check` limpio. El caso incremental anterior
(`incremental.json`, sin caché) queda como registro de la primera
entrega; `check_incremental.py` se actualizó a la definición caliente.

Veredicto por criterio:

- AC1 PASS — fases separadas (arranque, lectura/parseo, selección/consulta,
  serialización), p50/p95 y RSS pico con tamaño, hardware, caché,
  revisiones y comandos publicados.
- AC2 PASS — mismo corpus y contrato oráculo↔candidato, resultado y
  efectos comparados campo a campo sin omitir campos ni cambiar ranking.
- AC3 PASS (continuación) — en caliente (segunda invocación en adelante
  tras construir la caché reconstruible): vista `--plain` p95 83,1 ms y
  `--json` p95 94,5 ms ≤ 100 ms; lista JSON p95 275,2 ms ≤ 750 ms. Mismo
  corpus fijado de 10k (digest verificado intacto tras medir), mismo
  protocolo (proceso completo, afinidad 4 CPU, 30 reps, 5 warmups) y
  coste frío de construcción declarado: 295,4 ms en la primera
  invocación de `view_plain` (`cold_first_ms`, sin purgar la caché de
  páginas). Sin fetch remoto ni callbacks. La medición de la primera
  entrega (vista p95 392 ms) quedó como FAIL histórico de `c895554`.
- AC4 PASS — reducción demostrada del cuello sin romper mutaciones,
  frescura ni semántica: en el caso incremental 1k, las aperturas de
  Markdown por vista bajan de 1000 (base, también en caliente) a 1 en
  caliente y 2 tras mutar una tarea (solo se reparsea el fichero cambiado
  y la tarea vista), con la mutación visible al momento y la hermana
  intacta; crear/editar por el propio CLI con la caché caliente se ve en
  la lectura siguiente (test de integración). Salvedad declarada: un
  cambio de contenido que preserve tamaño+mtime+inodo+modo no se detecta
  hasta borrar la caché o usar `HODEI_BOARDS_NO_CACHE=1`.
- AC5 PASS — 100k exploratorio ejecutado con límites declarados (3 reps,
  sin multiplicadores universales ni SLA; lista JSON base 100k NOT_RUN
  declarado).
- AC6 PASS de proceso — integridad, frescura y equivalencia intactas.
  La primera entrega conservó candidato+evidencia con el FAIL de AC3
  declarado y propuso esta continuación (índice/caché reconstruible fuera
  del árbol canónico), que es la que se entregó encima con el mismo
  corpus fijado y la misma puerta. Nada se alteró en silencio: hardware
  (solo afinidad 4 CPU; la ubicación de la caché en medición se declara
  arriba), corpus fijado de 10k (digest `959138f0…cdf5` verificado intacto
  también tras la continuación), percentil, salida ni umbral.
- AC7 NOT_RUN — `profile`/`bench` de rust-anything incompatibles con el
  runtime (sin puente Node; oráculo Bun no perfila como proceso Node),
  registrado con salidas exactas; los p95 solo se acreditaron con el
  proceso completo, como exige el propio criterio. Sin cambios en esta
  continuación: el diagnóstico previo sigue vigente y no se reejecutó.
- AC8 PASS — consumo declarado: tope por sitio
  `min(parallelism con afinidad, 8)`; en la ruta caliente los sitios pueden
  solaparse (decode+stat) con hasta 10 hilos agregados observados bajo pin
  de 4 CPU en la verificación independiente y techo agregado teórico de 18
  sin pin; índice en memoria por snapshot reconstruible (RSS 10k lista JSON
  93,8→94,0 MiB); el paralelismo all-cores del demo Fuse no se importó y
  no se usa rayon.

Orden exacto ejecutado (reproducible): generar 1k/10k/100k con
`generate_corpus.py`; compilar base (`0655495`) y guardar copia; medir
base (`run_perf.py`, comandos startup,view_plain,view_json,view_missing,
list_count,list_plain,list_json,search_plain); compilar variante con
instrumentación y medir fases; optimizar; medir optimizado con el mismo
protocolo; comparar semántica oráculo↔opt y base↔opt sobre copias;
`check_incremental.py`; exploratorio 100k (opt completo, base
vista/count); arranque del oráculo; intentos rust-anything acotados;
suite del workspace y `cargo fmt --check`. Continuación: compilar el
candidato con la caché y guardar el binario de `c895554` como referencia;
tests nuevos de contrato; medición oficial con
`HODEI_BOARDS_CACHE_DIR` limpia apuntando fuera del corpus
(`cont-10k.json`), fases con `HDB21_TIMING=1` (`phases-cont.json`),
comparaciones semánticas base↔cont y oráculo↔cont sobre copias 10k del
mismo corpus, caso incremental actualizado con `strace`
(`incremental-cont.json`) y reverificación del digest del corpus fijado.
