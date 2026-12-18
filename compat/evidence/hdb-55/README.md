# HDB-55 — Des-flake de `concurrent_edits_never_lose_successful_updates`

Correctiva de HDB-49. Base: `4321bdc` (origin/main). Este documento recoge el
diagnóstico, la evidencia de reproducción pre/post y la corrección aplicada.
El runner reproducible es [`compat/runner/hdb55_receipt.py`](../../runner/hdb55_receipt.py);
los recibos JSON (`receipt-pre-fix.json`, `receipt-post-fix.json`) y los logs de
fallo (`logs-pre-fix/`) están en este directorio.

## Firma y frecuencia pre-fix

El test (`crates/hodei-boards/tests/task_mutations.rs:625`) lanza 16 procesos
`task edit 1 --add-label label-N` en paralelo sobre la misma tarea y acepta
solo dos resultados por proceso: éxito (`Updated task TASK-1`) o contención de
lock (`Edit failed: TASK-1 is being modified by another process; ...`).

Sonda pre-fix (binario de test ejecutado directamente, TMPDIR fuera de todo
repo Git):

- Secuencial: **19/20** en verde (1 fallo).
- Paralelo (10 tandas × 8 instancias del test en simultáneo): **9/80** en verde
  (71 fallos).

Los 72 fallos comparten una única firma, en dos variantes según la capa que
resolvía (conteos en `logs-pre-fix/`):

- 61 × `unexpected contention error: Task TASK-1 not found. Task lookups read
  only the local working copy; use 'backlog browser' to see tasks from other
  branches.` — aserción en `task_mutations.rs:657`.
- 11 × la misma firma con `Task 1 not found.`

Es decir: una edición concurrente no reportaba contención de lock, sino que la
tarea no existía. Nunca se perdió una actualización exitosa (las aserciones de
invariancia sobre etiquetas no fallaron); el fallo era de contrato de error en
la resolución previa al lock.

## Causa raíz (con evidencia)

Cadena de resolución anterior al lock, ejecutada dos veces por edición:

1. `task_edit_with_mode` en `crates/hodei-boards/src/cli.rs` carga todas las
   tareas (`load_all_tasks`) y resuelve el id pedido (`resolve_edit_target`,
   cli.rs). Si no aparece, error `Task 1 not found. ...` (variante «1»).
2. `edit_task` → `resolve_edit_target` en
   `crates/hodei-boards-backlog/src/mutate.rs` reescanea con
   `occupied_task_records` y resuelve de nuevo. Si no aparece, error
   `Task TASK-1 not found. ...` (variante «TASK-1»).

El escritor confirmado publica el fichero con un intercambio atómico:
`write_existing_file_atomically_with` (mutate.rs) escribe un temporal completo
`.task-1 - ....tmp` y lo intercambia con el destino vía
`renameat2(RENAME_EXCHANGE)` (`crates/hodei-boards-fs/src/lib.rs:
exchange_paths`), verificado con `strace` (una edición en solitario:
`renameat2(... RENAME_EXCHANGE) = 0`, `unlink(temp) = 0`). En teoría POSIX el
nombre destino nunca desaparece.

Evidencia de que en este host el hueco sí se observa:

- Sonda con un hilo lector listando `backlog/tasks` mientras 16 ediciones
  concurrentes escriben (12 rondas): en 7 de 12 rondas el lector observó
  instantes con el directorio **vacío** (sin `.md` y sin temporales), y en 2
  rondas una edición real devolvió `Task 1 not found`.
- Sonda mínima sin producto (ctypes `renameat2`, 30 000 ciclos
  escribir-temporal + publicar, hilo lector en paralelo) sobre el mismo
  volumen: con `RENAME_EXCHANGE`, **136 de 59 524** lecturas vieron ausente la
  entrada; con `rename` simple, **236 de 60 320**. Es decir, ni siquiera el
  rename clásico es continuamente observable sobre este filesystem.
- Control en tmpfs (`/dev/shm`, misma sonda): **0** ausencias en ambos modos.

Conclusión: es una **carrera de producto expuesta por el filesystem**
(btrfs `/var/mnt/DiscoAgentic`, kernel 7.3.6-ogc4.1.fc45): la publicación por
rename no es observable de forma continua por un escaneo concurrente. Como
ningún syscall de publicación evita el hueco en este volumen (lo demuestra la
sonda con rename simple), el sitio correcto de la corrección es el lector: la
resolución previa al lock debe tolerar la desaparición transitoria acotadamente
antes de declarar «no encontrado», igual que el contrato de lock ya presupone
reintentos ante contención.

## Corrección aplicada (sin relajar ninguna aserción del test)

El test no se tocó: sigue aceptando solo éxito o contención exacta, y sigue
verificando que ninguna etiqueta de una actualización exitosa se pierde y que
ninguna de una edición contendida se aplica.

- `crates/hodei-boards-backlog/src/mutate.rs`
  - `resolve_edit_target` se parte en `resolve_edit_target_once` (escaneo
    único, cuerpo intacto) envuelto por `retry_transient_not_found`: reescanea
    hasta 25 veces con 10 ms de pausa solo ante `MutationError::NotFound`.
    Cualquier otro error (ambiguo, archivado, IO, validación) se devuelve al
    primer intento; agotado el presupuesto se devuelve el mismo `NotFound`.
  - `acquire_task_lock_with_transient_retry`: la comprobación de existencia
    previa a crear el directorio de lock puede caer en el mismo hueco y dar
    `TaskMoved` en vez de contención; se reintenta con el mismo presupuesto
    acotado solo ante `TaskMoved`. Un fichero genuinamente movido o borrado
    sigue produciendo `was moved or removed by another process`.
  - Regresión focalizada: tres tests unitarios del helper en
    `mutate::rollback_tests` (se recupera cuando la tarea reaparece; falla
    cerrado con el mismo error al agotarse el presupuesto; no reintenta
    errores no transitorios).
- `crates/hodei-boards/src/cli.rs`
  - La precarga de `task_edit_with_mode` adopta el mismo presupuesto (25
    reescaneos con 10 ms) solo cuando ningún id resolvió y todos los fallos
    son `not found`. Ambigüedad u otros errores no reintentan; una tarea
    realmente inexistente sigue fallando con los mismos mensajes
    (`Task 1 not found. ...` + `No changes were applied.`), con ~250 ms de
    latencia adicional acotada en el peor caso.

## Resultados post-fix

Sonda idéntica a la pre-fix (`hdb55_receipt.py --label post-fix`):

- Secuencial: **20/20** en verde.
- Paralelo (10 tandas × 8): **80/80** en verde.
- Total: **100/100** (pre-fix: 28/100).

Suites corridas con el fix:

- `cargo test --offline -p hodei-boards-backlog --lib transient_not_found_retry`:
  3/3 nuevos tests.
- `cargo test --offline --test task_mutations`: 35/35 (incluye la análoga
  `concurrent_edits_with_the_same_expected_revision_...`).
- `cargo test --offline --workspace --no-fail-fast` (con
  `CARGO_BUILD_JOBS=8`): **730 pasados, 0 fallidos, 0 ignorados** en 57
  binarios de test, exit 0.
- `cargo fmt --all --check`: limpio.

## Riesgos residuales

- La ventana del filesystem también puede afectar a otros lectores sin reintento
  (p. ej. `task view` en el instante exacto de un commit ajeno podría seguir
  viendo un `not found` transitorio). El alcance de HDB-55 es la ruta de
  edición concurrente; extender la tolerancia a todo el escaneo general queda
  fuera de esta correctiva.
- Bajo carga extrema, un hueco de rename podría superar el presupuesto de
  25 × 10 ms; en ese caso el comportamiento vuelve a ser el error anterior
  (`not found` / `moved or removed`), nunca una pérdida silenciosa de datos:
  el presupuesto agotado falla cerrado.
- El test sigue siendo sensible a la observabilidad del filesystem; ahora pasa
  porque el producto cumple su contrato (éxito o contención) incluso cuando el
  rename ajeno no es continuamente observable.
