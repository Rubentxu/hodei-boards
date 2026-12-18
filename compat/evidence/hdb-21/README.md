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
- `read_task_dir` paralelo con trabajadores acotados
  (`min(parallelism con afinidad, 8)`; directorios <64 ficheros en
  secuencial), orden y primer error IO preservados por construcción.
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
son hilos std acotados por afinidad (≤4 bajo el pin de 4 CPU).

Veredicto por criterio:

- AC1 PASS — fases separadas (arranque, lectura/parseo, selección/consulta,
  serialización), p50/p95 y RSS pico con tamaño, hardware, caché,
  revisiones y comandos publicados.
- AC2 PASS — mismo corpus y contrato oráculo↔candidato, resultado y
  efectos comparados campo a campo sin omitir campos ni cambiar ranking.
- AC3 FAIL — lista JSON p95 507 ms ≤ 750 ms PASS; vista p95 392 ms (texto)
  / 364 ms (JSON) > 100 ms FAIL. Brecha: la carga completa por invocación
  (pared ~210 ms con 4 trabajadores; parseo 451 ms-trabajador) ya supera
  la puerta antes de renderizar. Sin fetch remoto ni callbacks (medición
  local). Este FAIL bloquea el Done; no se declara PASS.
- AC4 PASS con salvedad declarada — reducción demostrada del cuello
  (render JSON 7774→74 ms; carga 576→210 ms) sin romper mutaciones,
  frescura ni semántica (suite completa en verde); ninguna lectura extra
  por mutación pequeña (mismo conjunto abierto que la base). Salvedad: no
  hay caché persistente, así que cada invocación sigue cargando el corpus;
  ese coste residual es el hueco de AC3.
- AC5 PASS — 100k exploratorio ejecutado con límites declarados (3 reps,
  sin multiplicadores universales ni SLA; lista JSON base 100k NOT_RUN
  declarado).
- AC6 PASS de proceso — integridad, frescura y equivalencia intactas;
  ante el FAIL de AC3 se conserva candidato+evidencia y se informa la
  brecha para decisión del supervisor (continuar con resolución de vista
  por índice/caché reconstruible o decisión explícita de alcance). Nada
  se alteró en silencio: hardware (solo afinidad 4 CPU), corpus fijado de
  10k (digest verificado intacto tras medir), percentil, salida ni umbral.
- AC7 NOT_RUN — `profile`/`bench` de rust-anything incompatibles con el
  runtime (sin puente Node; oráculo Bun no perfila como proceso Node),
  registrado con salidas exactas; los p95 solo se acreditaron con el
  proceso completo, como exige el propio criterio.
- AC8 PASS — consumo declarado: ≤4 trabajadores bajo el pin (tope 8),
  índice en memoria por snapshot reconstruible (RSS 10k lista JSON
  93,8→94,0 MiB); el paralelismo all-cores del demo Fuse no se importó.

Orden exacto ejecutado (reproducible): generar 1k/10k/100k con
`generate_corpus.py`; compilar base (`0655495`) y guardar copia; medir
base (`run_perf.py`, comandos startup,view_plain,view_json,view_missing,
list_count,list_plain,list_json,search_plain); compilar variante con
instrumentación y medir fases; optimizar; medir optimizado con el mismo
protocolo; comparar semántica oráculo↔opt y base↔opt sobre copias;
`check_incremental.py`; exploratorio 100k (opt completo, base
vista/count); arranque del oráculo; intentos rust-anything acotados;
suite del workspace y `cargo fmt --check`.
