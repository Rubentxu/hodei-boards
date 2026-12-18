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

PENDIENTE DE RELLENO TRAS LAS MEDICIONES: tabla base vs optimizado
(p50/p95/RSS por recorrido), veredicto AC1–AC8, cuello optimizado y
desviaciones. Los JSON de reportes (`base-10k.json`, `opt-10k.json`,
`phases-base.json`, `semantics-oracle-vs-candidate.json`,
`exploratory-100k.json`) son la evidencia numérica; este README solo los
resume.
