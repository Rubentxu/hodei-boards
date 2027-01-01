# Verificación de tareas con `hodei-boards task run`

`hodei-boards task run <id>` ejecuta un comando de verificación en la raíz
del proyecto, registra un recibo durable de la ejecución, adjunta evidencia
observada al criterio seleccionado y devuelve el código de salida del
comando. Es el camino simple para convertir un código de salida real en
evidencia atribuida sin orquestar `task evidence` y `task execution` a mano.

## Uso

```sh
hodei-boards task run <id> \
  --criterion <n|hash:<sha256>> \
  --command "<comando>" \
  --authorize-local \
  [--key <clave-idempotencia>] [--code-revision <rev>] \
  [--producer <nombre>] [--method <texto>] \
  [--timeout-ms <ms>] [--max-output-bytes <bytes>] \
  [--artifact <locator>] [--note <texto>] [--json]
```

- `--criterion` usa el mismo selector que `task evidence`: número actual
  (1-based) o `hash:<sha256>` del texto observado.
- `--authorize-local` es obligatorio: los comandos pueden proceder de datos
  sincronizados y se tratan como datos no confiables. Sin autorización local
  explícita no se ejecuta nada y no se escribe recibo ni evidencia.
- El comando se ejecuta con `sh -c` en la raíz del proyecto, sin abrir red
  propia ni crear un ejecutor remoto. No hereda capacidades de Fabric.
- `--code-revision` fija la revisión de código; si se omite, se observa el
  `HEAD` de Git del proyecto y, si no hay revisión observable, se declara
  `unknown`.

## Contrato del recibo

El recibo se guarda en el outbox operacional durable (el mismo diario que
usa el servicio de ejecución) bajo la clave `run-receipt:<receiptId>`, y sus
campos se reflejan en el registro de evidencia `support` (conocimiento
`observed`). La salida bruta del comando no se guarda: solo su huella.

| Campo JSON        | Significado                                                        |
| ---                   | ---                                                                |
| `schemaVersion`     | `hodei-boards/run-receipt@1`                                       |
| `receiptId`         | Identidad determinista derivada de tarea y clave                   |
| `idempotencyKey`    | Clave explícita o derivada por defecto                             |
| `taskId`            | Tarea del recibo                                                   |
| `criterionHash`     | Identidad estable del criterio                                     |
| `criterionText`     | Texto del criterio observado al ejecutar                           |
| `criterionIndex`    | Número de presentación observado al ejecutar                       |
| `command`           | Comando ejecutado con secretos redactados                          |
| `commandDigest`     | SHA-256 del comando original antes de redactar (sin guardar el secreto) |
| `exitCode`          | Código de salida del proceso o código fail-closed declarado        |
| `durationMs`        | Duración en milisegundos                                           |
| `codeRevision`      | Revisión de código observada o declarada                           |
| `outputDigest`      | SHA-256 de la salida capturada (stdout seguido de stderr)          |
| `result`            | `pass` si el código es 0; `fail` en cualquier otro caso           |
| `termination`       | `exited`, `timed-out`, `output-limit-exceeded` o `spawn-failed`   |
| `producer`, `method` | Procedencia registrada en el recibo y la evidencia               |
| `taskRevision`      | Revisión del fichero de tarea observada al ejecutar                |
| `timeoutMs`, `maxOutputBytes` | Límites aplicados                                       |
| `artifacts`, `note` | Adjuntos opcionales (solo referencias)                             |
| `recordedAt`        | Instante de registro en segundos Unix                              |

La evidencia adjunta queda en el almacén de evidencia con `command`,
`exitCode`, `durationMs`, `codeRevision`, `outputDigest`, `receiptId` y
`termination`.

## Códigos de salida y límites declarados

- El comando terminado normalmente propaga su código de salida (0 éxito).
- Un código 0 deja evidencia observada `verified` y vigente para la revisión
  actual; un código distinto de 0 registra `failed` y nunca marca el
  criterio como cumplido.
- Los límites declarados fallan cerrados y matan el grupo de procesos del
  comando:
  - tiempo: por defecto 30000 ms, máximo 300000 ms (`--timeout-ms`); al
    agotarse se registra `timed-out` y se sale con 124;
  - salida: máximo 65536 bytes capturados entre stdout y stderr
    (`--max-output-bytes`); al excederse se registra
    `output-limit-exceeded` y se sale con 125;
  - fallo de arranque: `spawn-failed` y salida 126.
- Los rechazos de validación o autorización salen con 1 sin ejecutar.
- Las opciones booleanas de `task run` (`--authorize-local`, `--plain`,
  `--json`, `--help`) no aceptan valor inline: `--authorize-local=false`
  falla cerrada con salida 1 sin ejecutar ni autorizar.
- Un resultado `fail` nunca devuelve código de salida cero: el código del
  proceso se acota a 1..=255 (un código negativo o cero observado sale 1).
  Un comando muerto por señal sale 128+señal.
- Todos los campos que alimentan la evidencia (`--note`, `--artifact`,
  `--producer`, `--method`, comando redactado, revisión y clave) se validan
  con las mismas reglas del almacén antes de ejecutar el comando y antes de
  escribir el recibo: una entrada inválida falla cerrada sin ejecutar nada,
  sin recibo y sin evidencia, y la misma clave sigue siendo utilizable.
- Al terminar el comando (salida, timeout o exceso de salida) se mata el
  grupo de procesos completo, no solo al hijo directo: los descendientes en
  segundo plano se terminan aunque el hijo directo ya haya salido y no
  pueden retener los pipes de captura ni quedar huérfanos. La unión de los
  hilos de captura está acotada a `CAPTURE_JOIN_GRACE = 1000 ms` por hilo
  (stdout y stderr se unen secuencialmente), así que el peor caso declarado
  es de unos 2 s tras matar el grupo.

## Idempotencia y frescura

- Repetir la misma ejecución con la misma clave (`--key`) devuelve el recibo
  y la evidencia ya guardados sin volver a ejecutar ni duplicar filas. Usar
  la misma clave con otro comando, criterio o revisión falla cerrado.
- El conflicto compara el comando redactado y además la huella SHA-256 del
  comando original (`commandDigest`): dos comandos que solo difieren en el
  secreto redactado se consideran ejecuciones distintas y fallan cerrado en
  lugar de hacer replay. El comando original y su secreto nunca se guardan.
- Sin clave explícita se deriva una clave determinista de tarea, criterio,
  revisión de código y comando.
- Dos invocaciones concurrentes con la misma clave se serializan con un
  candado exclusivo por recibo en `backlog/.locks`: una ejecuta y escribe el
  recibo y la otra espera (como máximo su límite de tiempo más 5000 ms,
  `RUN_LOCK_WAIT_MARGIN_MS`) y responde con replay del recibo guardado. Si la
  espera se agota, falla cerrada con error de contención sin ejecutar nunca
  una copia.
- La evidencia registra la revisión de código. Un cambio posterior se expone
  al consultar con `task evidence list --require-freshness
  --current-code-revision <nueva>` (o en la API/MCP con
  `requireFreshness` y `currentCodeRevision`), donde el soporte pasa a
  `stale-revision` y deja de acreditar; el registro se conserva como
  historia.

## Consulta del recibo

- **CLI**: la salida de `task run --json` contiene `receipt`, `evidence` y
  `replayed`; `task evidence list <id> --json` muestra el registro `support`
  con los campos del recibo.
- **Dossier**: el dossier JSON incluye el plano de evidencia verbatim y la
  presentación en texto añade las líneas `run-receipt`.
- **API local**: `GET /api/tasks/{id}/evidence` devuelve los registros y
  `GET /api/tasks/{id}/runs` devuelve los recibos de ejecución derivados del
  plano de evidencia.
- **MCP**: la herramienta `task_evidence_list` devuelve el informe de
  evidencia con los mismos campos del recibo en cada soporte.

## Seguridad y límites

- Los comandos son datos no confiables: ejecutarlos exige autorización local
  explícita (`--authorize-local`), límites temporales y de salida, y no se
  imprime ni almacena la salida bruta.
- Los secretos se ocultan antes de guardarlos o mostrarlos en el comando, en
  las notas y en los localizadores de `--artifact`: tokens `Bearer`,
  credenciales en URL, opciones de credenciales (`--token`, `--password`,
  `--api-key`, …) y asignaciones de entorno cuyo nombre parece secreto.
- En el perfil alojado, `GET /api/tasks/{id}/runs` aplica el mismo
  confinamiento que la lectura de evidencia: directorio `.evidence` y
  fichero de registro de la tarea confinados a la raíz (un symlink que
  escape responde 404 uniforme con auditoría y sin rutas).
- Registrar evidencia nunca cambia el estado de la tarea ni la cierra. La
  aceptación sigue siendo una decisión explícita con actor
  (`task evidence accept --accept-by <actor>`).
- No se abre red propia ni se crea otro ejecutor remoto; el recibo reutiliza
  el outbox durable y la evidencia reutiliza el almacén de evidencia.

## NOT_RUN declarados

- El perfil alojado (hosted) no compone proveedor de ejecución local: no hay
  ejecución de comandos por HTTP ni endpoint de escritura que ejecute
  comandos. `task run` es una superficie local.
- No se ejecuta ni se publica nada en Fabric; `task run` no sustituye a
  Fabric ni emite publicaciones.
- No hay cierre automático de la tarea ni aceptación implícita; se requiere
  `task evidence accept --accept-by`.
- No se persiste la salida bruta ni se reproduce en pantalla; solo se expone
  su huella SHA-256.
- Los comandos con caracteres de control (incluido multilínea) no se aceptan
  como comando registrable; esta limitación se declara en lugar de recortar
  la evidencia.
- Un descendiente que escape del grupo de procesos creando una sesión nueva
  (`setsid`) no es alcanzado por el `killpg`; la unión de la captura sigue
  acotada por la gracia declarada de 1000 ms por hilo (peor caso unos 2 s),
  pero ese proceso podría sobrevivir. Se declara como NOT_RUN residual, no se
  cubre.
- La espera del candado de idempotencia concurrente no es infinita: agotado
  el margen declarado se devuelve error de contención en lugar de esperar
  indefinidamente.
