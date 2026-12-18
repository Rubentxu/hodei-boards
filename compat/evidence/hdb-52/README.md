# HDB-52 — Aceptación integral: recorrido de principio a fin

Este directorio guarda la evidencia de la aceptación del evolutivo Agent
Skills (A01–A10 y correctivas). El recorrido es único y usa un solo
proveedor autorizado: el binario local de Hodei Boards sobre un proyecto
temporal. El oráculo Backlog.md fijado solo se usa para el contraste del
AC2. La evidencia vive en `receipt.json`, la genera
`compat/runner/hdb52_receipt.py` y este fichero es la documentación mínima
de uso y recuperación (AC4).

## Cómo ejecutar el recorrido

Desde la raíz del repo, con temporales fuera de `/tmp` y fuera de todo
repositorio Git (los directorios deben existir o `cargo` los crea):

```bash
TMPDIR=/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/tmp-hdb52/tmp \
CARGO_TARGET_DIR=/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/tmp-hdb52/target \
  python3 compat/runner/hdb52_receipt.py
```

El runner compila el candidato, ejecuta el recorrido sobre copias frescas
del fixture `compat/fixtures/minimal-project` (bajo `TMPDIR`, nunca sobre
el repo), corre la suite completa del workspace una sola vez, y escribe
`compat/evidence/hdb-52/receipt.json` con veredictos por AC. Sale con
código 1 si algún caso es FAIL. Sin variables, usa `TMPDIR` del entorno y
`lab/tmp-hdb52/target` bajo un ancestro del repo cuando existe. Para
depurar solo el recorrido sin la suite completa se puede fijar
`HDB52_SKIP_WORKSPACE=1`; el recibo lo declara (`workspace.mode`) y ese
modo no vale como aceptación.

## Qué hace el recorrido (AC1)

1. **Descubrimiento:** `initialize` + `tools/list` por MCP. El candidato
   anuncia 45 herramientas: 31 baseline + 14 extensiones.
2. **Contexto:** cápsula de contexto de la tarea (`task_context_capsule`)
   con revisiones vigentes por fuente, ámbito autorizado y huecos
   declarados (`omissions`, `blockers`). Consumirla no escribe nada.
3. **Claim:** claim nativo de «alice»; el segundo escritor («bob») queda
   contendado y la elegibilidad lo explica (`held-by-other`).
4. **Trabajo y validación por delta:** evidencia ejecutada de verdad
   (`--run true/false`, más un `not-run` declarado), un recibo de
   ejecución PASS que por sí solo no acredita ni cierra, una edición de un
   criterio que deja obsoleta solo su ligadura, y la re-ejecución fresca
   únicamente de lo pendiente reutilizando lo vigente verbatim.
5. **Cierre:** aceptación registrada y cierre a `Done` solo después de
   que los tres criterios están verificados; el expediente resultante
   muestra el coste operativo derivado y sus desconocidos declarados
   (la duración ejecutada registrada sigue `unknown`, nunca cero).
6. **Recuperación:** ver abajo.

## Cómo recuperarse de los estados intermedios

- **Claim vivo abandonado por su dueño:** el lease no se roba. El mismo
  actor, desde un proceso nuevo, renueva con actor + generación
  (`task renew TASK-N --actor <actor> --generation <n>`) y sigue con la
  misma generación, sin duplicar efectos. Otro actor solo toma la tarea
  tras la liberación o la expiración; la generación antigua queda cercada
  («stale claim generation»). Lo prueba la suite
  `cross_harness_claims` (`same_actor_new_instance_adopts_claim_and_live_operation`,
  `hosted_recovery_adopts_operation_without_duplicating_effects`) y el
  tramo de recuperación del propio recorrido.
- **Tarea cerrada que el dueño reabre:** editar el estado a
  `In Progress` conserva criterios, marcas y evidencia; la evidencia
  vigente sigue acreditando porque la identidad del criterio no cambió.
  Si lo que cambia es el texto de un criterio, su evidencia pasa a
  histórica (`stale`) y solo ese criterio se ejecuta de nuevo.
- **Recibo PASS suelto:** no cierra ni acredita nada. Hay que registrar
  la evidencia ejecutada, esperar a que el informe la derive como
  verificada y cerrar después, en ese orden.
- **Cápsula o expediente parciales:** los huecos vienen declarados
  (`omissions`, presupuestos, métricas `unknown` con causa). No se
  rellenan con ceros ni con otra fuente: se trabaja con lo declarado o
  se declara el `NOT_RUN`.

## AC2: compatibilidad previa

El runner repite crear → consultar → editar → cerrar contra el oráculo
fijado y contra una tarea convencional sin bloque `hodei:` en el
candidato, y compara la semántica (`Done`, criterios marcados, resumen
final, formato). La evidencia de HDB-44 no se adopta: el código cambió
desde su HEAD de recibo (el runner lo comprueba con `git diff` y lo
registra). La de HDB-50 se adopta solo como corroboración de identidad
donde la superficie de descubrimiento no cambió, y aun así el anuncio y
el contraste se re-ejecutan aquí en fresco.

## NOT_RUN (AC3)

El registro completo y honesto, con causa por entrada, está en el campo
`not_run` de `receipt.json` (hereda los de HDB-36/HDB-43…HDB-54 que siguen
vigentes). En resumen: viajes visuales de navegador (sin binario en el
entorno), TUI interactiva por PTY (sin harness verificado), servidor HTTP
alojado standalone (no existe por diseño: el router se compone en
proceso), publicación en registry (sin destino autorizado), plataformas
macOS/Windows (solo Linux), carrera multiproceso sobre PostgreSQL real
(sin clúster en este recorrido), expediente alojado extremo a extremo,
tramo vivo de Fabric/JVM y tramos vivos de Guard/AgentChanges. Ninguno
está marcado PASS.
