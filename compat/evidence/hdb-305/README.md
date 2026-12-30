# HDB-305 — Certificar y promover el servicio de equipo (KUBE-29)

Ensayo en vivo y reproducible sobre un clúster **efímero** kind
`hdb305` (provider Podman), destruido al terminar junto con el
registro local. El runner
[`run_team_certification_exercise.py`](run_team_certification_exercise.py)
ejecuta la secuencia completa y escribe [`receipt.json`](receipt.json)
con 105 checks (103 PASS, 2 NOT_RUN declarados, 0 FAIL; ver
«Corrección tras dictamen goldfish»), los comandos registrados
globalmente (no por check; las fases HTTP no registran comando por
petición), los digests de imagen y chart, la matriz de diferencias por
interfaz, los SLO medidos por perfil y cada caso de la puerta de
promoción ejecutado con su veredicto.

Se repite el recorrido multiproyecto de
[HDB-298](../hdb-298/README.md) —dos proyectos homónimos (misma
`project_name` «Same Name», distinta instancia `proj-a`/`proj-b`,
misma `TASK-1` con centinela distinto)— sobre el **servicio de
equipo** desplegado con el chart Helm en perfil `team` (HDB-293):
dos namespaces (`hdb305-a`, `hdb305-b`), un `serve-team` por
proyecto tras TLS, y un **actor distinto por interfaz** (sujeto HRN
y token propios; al servidor solo llegan SHA-256 de los tokens).

## Las seis interfaces y sus agentes

| # | Interfaz | Actor (identidad distinta) | Dónde se ejercitó |
| --- | --- | --- | --- |
| 1 | CLI remota con perfiles (HDB-287) | `User/cli-hdb305` | Proceso real contra el pod A (y B) por túnel TLS |
| 2 | MCP remoto Streamable HTTP (HDB-295) | `User/mcp-hdb305` | Cliente HTTP sintético propio (declarado) contra el pod A (y B) |
| 3 | SDK con transporte de equipo (HDB-294) | `User/sdk-hdb305` | Consumidor Node 24 con `RemoteBoardsClient` del tarball empaquetado en la corrida |
| 4 | Web servida: API del navegador con puerta (HDB-281) + shell GUI | `User/web-hdb305` | Cliente HTTPS contra el pod A (y B) |
| 5 | WebMCP en la GUI servida (HDB-288) | `User/webmcp-hdb305` | Bridge HTTP del pod A (tools/sesión/consentimiento/execute) + sonda de navegador Chromium |
| 6 | MCP stdio local (HDB-290) y Code Mode de equipo (HDB-289) | actor local `stdio-hdb305` / worker `code-hdb305` | Dos procesos stdio contra las copias locales sembradas; worker `code-mode-worker` de host |

El resto de identidades son infraestructura del ensayo, no una
séptima interfaz: `User/tmp-hdb305` (actor desechable para la
revocación en caliente vía admin) y `ServiceAccount/admin`
(diagnósticos y `/admin/revoke` en el listener loopback del pod).

## Lote ejercitado (exacto)

| Pieza | Valor ejercitado |
| --- | --- |
| Binario build-once (fuente `f477cc9f7dc3…`) | `hodei-boards 0.1.0 (revision f477cc9f7dc3, profile release)`, SHA-256 `acedd7fb710b7663e36744d1f91ac14410de8ab4ce21074fa205a7d19bc6d9cf`, glibc requerida 2.39 |
| Imagen de app (`registry:5000/hodei-boards/image`) | `sha256:13412f3cfe5f0e9ecd02bacdee90e96b0ebd2203eb453ab297655208b610108a` |
| Chart OCI `hodei-boards` versión `0.2.0-rc.1` | `sha256:f91c544f284224c7cb3e13fb66ad90e9822f02011f97c2604defa36464082a17` (push, cabecera del registro y pull coinciden) |
| Imagen de mantenimiento (`python:3.12-slim` por digest) | `sha256:65372a275caf83b5ec18958dff902c46ee84f8a3199210f158dd160e7d14ba23` |
| SDK (tarball empaquetado en la corrida) | `99603b668f07494fa1926fcbffe0addae375136afbf1bd70fa8955f6052e0a0b`, 43276 bytes —**idéntico al blob SDK de HDB-298**—; Node v24.21.0, TypeScript 7.0.2, instalado offline en un consumidor limpio |
| Plataforma | kind v0.33.0 (nodo `kindest/node` v1.37.0, un nodo), provider Podman 6.2.1, kubectl cliente v1.38.0, helm v4.3.3; CNI kindnetd; StorageClass `standard` (local-path, **no CSI**); claims `ReadWriteOncePod` 1Gi; namespaces con PodSecurity `enforce=restricted` |

El binario se construyó limpio desde `f477cc9` con
`scripts/build_once.py` **antes** de que este directorio de evidencia
existiera en el árbol (un primer intento con el runner ya escrito
quedó marcado `dirty` y se rehízo sacando el runner del árbol
durante la compilación). Por eso el recibo registra
`gitTreeDirtyAtStart=true` en la corrida del ejercicio —hay ficheros
de evidencia sin commitear— mientras que la revisión embebida en el
binario es exactamente `f477cc9f7dc3` y su SHA-256 es el de la tabla.
Ningún fichero de producto se tocó.

La siembra de cada PVC usa el mecanismo de HDB-299 sin modificarlo:
proyecto local creado con el binario (`init «Same Name»` + tarea
centinela), tar con manifiesto construido en el host
(`deploy/backup-job/volume_job.py`) y restaurado al PVC vacío por un
Job de mantenimiento (`RESTORE_OK files=2` por instancia). La
instalación de equipo es desde el chart OCI con
`profile=team` (`values-team.yaml`), Secret del operador creado por
nombre (identidades/policy/TLS, nunca valores en el repo) y
`persistence.existingClaim` sobre el PVC sembrado.

## Comando reproducible (sin secretos)

```sh
CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \
  python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
  --receipt target/hdb279-receipt.json
python3 compat/evidence/hdb-305/run_team_certification_exercise.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --build-receipt target/hdb279-receipt.json
python3 deploy/promotion/test_check_promotion.py   # 36 casos offline del gate
```

El runner exige `MemAvailable >= 20 GiB` antes de crear el clúster
(en esta pasada: 60 457 320 kB) y construye la imagen **por digest**
en un `registry:2` de laboratorio (loopback en el host, alias
`registry` en la red kind). Nada sale de loopback/red kind. Código
de salida: 0 si ningún check falló (los NOT_RUN declarados no lo
cuentan como fallo); 1 si un check falló; 2 si falta un
prerrequisito.

Resultado de la corrida registrada: **103 PASS, 2 NOT_RUN, 0 FAIL**
(105 checks). AC1: **PASS con salvedades** (NOT_RUN declarados).
AC2: **PASS como proceso con huecos** (abajo).

## Corrección tras dictamen goldfish

El dictamen fue **APTO CON SALVEDADES** (lote y mutaciones
corroborados). Esta corrección enmienda la evidencia sin repetir
el ejercicio kind: se reclasifica lo impugnado y los conteos
quedan en **103 PASS + 2 NOT_RUN + 0 FAIL sobre 105**.

1. `notRun` del recibo incorpora la cancelación en CLI remota
   (acotada: la CLI solo expone `create`/`view`/`list`; sin hueco
   oculto evidenciado) y `risks` queda poblado (`task_claim` no
   ejecutable en `serve-team` sin `with_claims`; huecos del gate
   NodePort/Group/2 réplicas/`envFrom` remitidos a HDB-337). El
   runner emite ambos en futuras corridas.
2. `webmcp_browser_probe` pasa de PASS a **NOT_RUN** (probe
   ejecutado en Chromium real sin `navigator.modelContext`) y
   `result.AC1` queda calificado (PASS con salvedades).
3. Matriz: la celda stdio/Reservar pasa a «presente en
   herramientas locales; no ejercitada en esta corrida» (la fase
   stdio solo ejercitó `task_view`/`task_edit`).
4. Cancelación: ninguna de las cinco cancela trabajo en vuelo
   (ids inexistentes 99/999/run inexistente, pre-aborto SDK,
   desconexión tras GET completo); la mecánica queda ejercitada
   contra peticiones inexistentes, no contra trabajo real.
5. «Un solo PUT» se atribuye al código SDK (`remote.ts`: único
   PUT y «the mutation was not retried»), no a un conteo del
   ejercicio.
6. `result.AC2` queda calificado: PASS como proceso con huecos
   (el gate por sí solo no detiene NodePort, subjects Group ni
   2 réplicas vivas; el doble escritor lo paran schema/RWOP y
   cada negativo reutiliza el rendered positivo variando el
   snapshot vivo).
7. «Comandos exactos» queda precisado: los checks llevan
   `id`/`ac`/`status`/`detail` y hay una lista global de comandos;
   las fases HTTP ni siquiera registran comando por petición.
8. Rotación: el 200 del token rotado se prueba por API con el
   token SDK; la interfaz Web con su actor no se reejercitó tras
   la rotación —así queda dicho en el texto—.

## Recorrido por interfaz (qué pasó de verdad)

| Etapa | Qué pasa |
| --- | --- |
| CLI remota (A) | `login` con token por entorno y `--ca-cert` (solo el digest queda en el fichero de perfiles), `task create` → `TASK-2`, `task view`/`list` releen la centinela A. Negativo: login forjado → `REMOTE_UNAUTHENTICATED` tipado, sin escribir nada en el directorio local. Login en B con su token; el token de A contra B → `REMOTE_UNAUTHENTICATED`. |
| MCP remoto (A) | `initialize` negociado `2025-06-18` con `Mcp-Session-Id`, `tools/list` (12 herramientas alojadas), `get_task TASK-1` con la centinela A. `task_claim` y `create_task` responden **`unsupported hosted tool`** (isError) —declarado, no simulado—. Cancelación `notifications/cancelled` → 202 y la sesión sigue viva (`ping` 200). Negativos: token forjado 401, sesión ajena (de `tmp`) 403, sesión desconocida 404, Origin `evil.example` 403; revocación en caliente del actor `tmp` por `POST /admin/revoke` → su siguiente llamada 401 y el actor MCP sigue operativo. |
| SDK equipo (A) | Lote empaquetado e instalado offline; `probe`, `viewTask` (revisión presente), `createTask` → `TASK-3`, `editTask` ligada a la revisión leída. Edición obsoleta → `REMOTE_CONFLICT` con la revisión vigente según el código SDK (`remote.ts`: `editTask` emite un único PUT y ante 409 lanza con «the mutation was not retried»; el ejercicio no contó PUTs); la ganadora queda intacta. Forjado → `REMOTE_UNAUTHENTICATED`; señal prem abortada → `CANCELLED` antes de ninguna petición. |
| Web (A) | Shell GUI servida (200, 4390 bytes), lista y vista de `TASK-1` con revisión, `POST /api/tasks` → `TASK-4` (201), `PUT` ligado a revisión. El segundo escritor con la revisión consumida recibe **409 `TASK_CHANGED`** y la ganadora no se mueve. Sin token/forjado/token-admin-como-usuario → 401. Desconexión del cliente a mitad de petición → relectura posterior coherente, misma revisión. |
| WebMCP (A) | `GET /api/webmcp/tools` (3 herramientas, consentimiento para mutaciones), sesión emitida ligada al principal `webmcp-hdb305`, `execute search_tasks` encuentra `TASK-1`. Mutación sin consentimiento → 409 `webmcp-consent-required`; consentimiento `false` → 403 sin escribir; con consentimiento explícito crea `TASK-5`. Revocar la sesión → el siguiente `execute` 409 `webmcp-session-unknown`. Sonda Chromium (Playwright 160.0.8195.19): `navigator.modelContext` **ausente** —el perfil de navegador queda FAIL, el bridge HTTP PASS, como en HDB-298—. |
| MCP stdio (A/B locales) | Dos procesos `mcp start --cwd` independientes (48 herramientas): cada uno ve solo su centinela; A edita `TASK-1` ligada a la revisión SHA-256 del fichero y la edición obsoleta posterior se rechaza sin tocar la ganadora; `notifications/cancelled` no tumba el proceso; cerrar A deja B sirviendo; `--cwd` inexistente → salida 1 sin frames. |
| Code Mode (host) | Worker real (`ping` ready, imagen Python fijada por digest): recetas de solo lectura sobre A y B emiten los títulos de **su** proyecto; auditoría durable (2 líneas); frame `cancel` → `cancel_ack` y el worker sigue respondiendo. En el pod: `codeMode {requested:false, enabled:false, reasons:[not_requested]}` leído de `/admin/diagnostics` —**NOT_RUN por construcción** (abajo)—. |

Contenido final en A: `TASK-1` título «Tarea homonima A HDB305» con
la descripción editada por Web; tareas creadas por interfaz
CLI=`TASK-2`, SDK=`TASK-3`, Web=`TASK-4`, WebMCP=`TASK-5`. En B solo
existe su `TASK-1` centinela. Ningún centinela cruza de instancia.

## Casos AC1 transversales

- **Restauración** —con el escritor parado y verificado sin pods—:
  Job de respaldo de HDB-299 sobre el PVC de A → tar
  `f305f7ba…45406` (5019 bytes, 7 ficheros, manifiesto verificado en
  el host e `integrity_check` SQLite `ok`). Negativo ejecutado en el
  Job: SHA-256 esperado falso → `RESTORE_REJECTED reason=sha256-mismatch`,
  exit 1, sin instalar nada. Restauración correcta a un PVC nuevo en
  un namespace nuevo (`hdb305-c`, claim `-restored`), instalación de
  una **instancia de equipo nueva** sobre ese volumen y reconciliación
  por API antes de escribir: la `TASK-1` releída coincide (título,
  descripción editada por Web, revisión `a3ee8fe4…`) y solo entonces
  se acepta una escritura nueva (`TASK-6` creada en la instancia C).
- **Rotación** —el mecanismo de HDB-293—: se sustituye el contenido
  del Secret del operador (token del actor SDK rotado) sin tocar el
  release y `kubectl rollout restart` reinicia el pod. El token
  anterior pasa a 401 en la API y el token rotado responde 200 a `GET /api/tasks/TASK-1` y el SDK
  con el nuevo token lee `TASK-1`; la interfaz Web con su actor
  `web-hdb305` no se reejercitó tras la rotación. La revocación en caliente de HDB-295 (sin
  reinicio) se ejercitó sobre el actor desechable en la fase MCP.
- **Conflicto** —edición concurrente con revisión—: SDK
  (`REMOTE_CONFLICT`; el único PUT es propiedad del código SDK en
  `remote.ts`, no un conteo del ejercicio), Web (409 `TASK_CHANGED`) y MCP
  stdio (edición obsoleta rechazada) pierden contra la ganadora sin
  sobrescribirla; la revisión ganadora queda estable en los tres
  casos. WebMCP no liga por revisión (`update_task_status` no se
  ejercitó; su `create_task` exige consentimiento, no revisión).
- **Cancelación** —según la interfaz—: MCP remoto (notificación →
  202, sesión viva), MCP stdio (notificación → el proceso sigue),
  SDK (señal pre-abortada → `CANCELLED` sin petición), Web
  (desconexión del cliente → estado coherente), Code Mode (frame
  `cancel` → `cancel_ack`, worker vivo). La CLI remota no tiene una
  operación larga cancelable que forzar sin falsearla: su celda de
  cancelación es `NOT_RUN` por interfaz (abajo).

  Salvedad (dictamen goldfish): ninguna de las cinco cancelaciones
  ejercitadas cancela trabajo en vuelo —los ids 99 (MCP remoto) y
  999 (stdio) y el run de Code Mode son inexistentes, el SDK aborta
  antes de enviar y la desconexión Web llega tras un GET
  completo—; la mecánica de cancelación queda ejercitada contra
  peticiones inexistentes o ya terminadas, no contra trabajo real
  en curso.

## Matriz de diferencias por interfaz

| Capacidad del recorrido | CLI remota | MCP remoto | SDK equipo | Web servida | WebMCP | MCP stdio | Code Mode (host) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Crear tarea | Sí (`TASK-2`) | **No**: `unsupported hosted tool` | Sí (`TASK-3`) | Sí (`TASK-4`) | Sí con consentimiento (`TASK-5`) | Sí (48 herramientas locales) | No: solo lectura por diseño |
| Leer tarea con revisión | Sí (vista corta sin descripción) | Sí (`get_task`) | Sí (`viewTask` = probe+GET) | Sí | Solo búsqueda (`search_tasks`) | Sí | Sí (receta sobre input) |
| Editar ligada a revisión | **Sin comando de edición** | **No**: `unsupported hosted tool` | Sí, un único PUT según `remote.ts`; conflicto → `REMOTE_CONFLICT` sin reintentar | Sí; conflicto → 409 `TASK_CHANGED` | Solo `update_task_status` (no ejercitada) | Sí; conflicto → error tipado | No |
| Reservar (`claim`) | No expone claim | Anunciada, **no ejecuta** (sin claims compuestos en `serve-team`) | No | No ejercitada | No | Presente en herramientas locales; no ejercitada en esta corrida | No |
| Cancelación | NOT_RUN (sin operación larga) | Notificación 202 | `AbortSignal` → `CANCELLED` | Desconexión → coherente | Revocar sesión → 409 | Notificación → sigue vivo | Frame `cancel` → `cancel_ack` |
| Error de autorización | `REMOTE_UNAUTHENTICATED` tipado | 401/403/404 por causa | `REMOTE_UNAUTHENTICATED` | 401 genérico | 401 sin token; 409 de sesión | N/A (local, sin credencial) | N/A (worker sin credenciales) |
| Alcance real | Pod A/B por TLS+túnel | Pod A/B por TLS+túnel | Pod A/B por TLS+túnel | Pod A/B por TLS+túnel | Pod A (bridge) | Copias locales sembradas | Copias locales sembradas |

Diferencias que importan a un operador: la CLI remota es de
**crear/leer** (sin edición ni claim); el MCP remoto es de
**lectura** (ni crea, ni edita, ni reserva en esta composición,
aunque `tools/list` anuncia `task_claim`); el SDK y la Web sí
escriben con ligadura de revisión y semánticas de conflicto
distintas (excepción tipada con la revisión vigente frente a 409);
WebMCP escribe solo tras consentimiento explícito de un uso y su
ejecución en navegador depende de `navigator.modelContext`;
stdio y Code Mode no cruzan la red del clúster (corpusas locales).

El hallazgo `task_claim` merece nombre propio: `serve-team`
compone `HostedQueryService` **sin** `with_claims`, así que
`claim_task`/`renew`/`release` fallan cerrados con
`HostedClaimError::Storage` → «unsupported hosted tool». No se
corrige aquí (es código de producto, fuera del alcance de esta
certificación): queda registrado para el revisor.

## SLO medidos por perfil (sin umbrales inventados)

Método común: `warmup` declarado y excluido, percentiles
*nearest-rank* `ceil(p·n)`, errores contados. La regla de SLO
**derivada** (no prefijada) es única y explícita en el recibo:
`SLO p95 = ceil(2 × p95 observado en esta corrida)`. Las cifras de
las interfaces HTTPS incluyen el túnel `port-forward` (se observa
un suelo de ~50 ms en p50 que no aparece en el SDK en proceso;
no se comparan como si fueran equivalentes).

| Interfaz (operación) | n / warmup | p50 ms | p95 ms | máx ms | Recursos | SLO derivado p95 |
| --- | --- | --- | --- | --- | --- | --- |
| CLI remota (`remote task view`, proceso completo) | 20 / 2 | 51,5 | 64,5 | 68,7 | pod A 32052 KiB | 129 ms |
| MCP remoto (`tools/call get_task`, conexión nueva) | 30 / 3 | 49,6 | 54,5 | 59,0 | pod A 32052 KiB | 109 ms |
| SDK equipo (`viewTask` = probe+GET, en proceso) | 30 / 3 | 9,8 | 29,2 | 36,1 | pod A 32052 KiB | 59 ms |
| Web (`GET /api/tasks/TASK-1`, conexión nueva) | 30 / 3 | 51,0 | 55,1 | 55,7 | pod A 32052 KiB | 111 ms |
| WebMCP bridge (`GET /api/webmcp/tools`, conexión nueva) | 20 / 2 | 49,9 | 51,2 | 51,9 | pod A 32052 KiB | 103 ms |
| MCP stdio (`tools/call task_view`, proceso persistente) | 30 / 3 | 19,8 | 26,1 | 27,6 | proceso 14868 KiB RSS | 53 ms |
| Code Mode (`ping` al worker; no la receta) | 10 / 2 | 378,6 | 507,6 | 507,6 | worker 11400 KiB RSS | 1016 ms |

RSS del pod A: mediana de 3 lecturas de `/proc/1/status` (VmRSS)
del PID 1 (`serve-team` tras el `exec` del entrypoint): **32052 KiB**.
Errores en todas las series: 0. El detalle por serie (min/media/
método exacto) está en `slo` del recibo.

## Puerta de promoción (AC2, proceso de HDB-304)

La puerta es `deploy/promotion/check_promotion.py` con el snapshot
de `gather_snapshot.py` (Secretos solo por nombre). Es una puerta
concebida para el perfil **privado**; aquí se ejecuta sobre el
render de equipo **en vivo** con `--allowed-secret-name
hodei-boards-team` (el montaje del Secret del operador es legítimo
en este perfil) y con los digests esperados de imagen y chart de
esta corrida.

- **Positivo**: `PROMOTE` sin fallos, con los dos `NOT_RUN`
  honestos de kind (`networkpolicy-enforcement-not-evidenced`,
  `csi-driver-not-run`). Con `--strict` deniega por esos NOT_RUN.
- **Ruta pública/local expuesta** —NetworkPolicy viva sustituida
  por una con ingreso `0.0.0.0/0`, snapshot recogido de ese estado
  y política restaurada después—: `DENY`
  `networkpolicy-ingress-open`. **Hueco ejecutado**: con el Service
  en `NodePort` en vivo la puerta sigue `PROMOTE` (el snapshot ni
  siquiera recoge Services).
- **Doble escritor**: el render con `replicaCount=2` lo rechaza el
  schema del chart antes de la puerta (`value must be 1`); en vivo,
  escalar a 2 deja las fases `[Pending, Running]` —el volumen
  `ReadWriteOncePod` detiene al segundo—. **Hueco ejecutado**: con
  2 réplicas vivas la puerta sigue `PROMOTE` (no inspecciona
  réplicas).
- **Error de autorización**: `ClusterRoleBinding` real a
  `cluster-admin` para la SA de la app → `DENY`
  `broad-credentials-cluster-admin`. **Hueco ejecutado**: el mismo
  binding con subject `Group` sigue `PROMOTE` (subjects
  Group/User fuera de alcance, declarado). Los errores de
  autorización en tiempo de ejecución (401/403 tipados, revocación)
  se ejercitaron en el recorrido de cada interfaz.

Huecos conocidos que este uso de la puerta **no** cubre (declarados
en HDB-304, endurecimiento en HDB-337 —no implementado aquí—): sin
`--expected-image-*` no verifica; subjects Group/User ignorados;
`envFrom.secretRef` fuera de alcance; enforcement de CNI por nombre
de DaemonSet (`kindnetd` → NOT_RUN); y los dos ejercitados arriba
(tipo de Service y réplicas vivas, que ni se recogen).

## Veredictos por perfil

| Perfil | Veredicto | Base |
| --- | --- | --- |
| CLI remota | **PASS** | login/crear/leer reales contra el pod; forjado y cruzado tipados sin escribir en local |
| MCP remoto | **PASS con límites** | lectura, claim anunciado-no-ejecutable y create no soportado registrados tal cual; cancelación y revocación reales |
| SDK equipo | **PASS** | lote idéntico al de HDB-298, offline; conflicto según el único PUT de `remote.ts` y cancelación previa tipados |
| Web | **PASS** | shell, crear/editar/leer durables en el pod y conflicto 409 limpio |
| WebMCP | **Bridge PASS / navegador FAIL** | bridge HTTP completo con consentimiento; `navigator.modelContext` ausente en Chromium 160.0.8195.19 (como en HDB-298) |
| MCP stdio | **PASS** | dos procesos homónimos aislados, edición ligada, cancelación y cierre sin daño colateral |
| Code Mode | **Host PASS / pod NOT_RUN** | worker y recetas reales en host; en el pod, deshabilitado por construcción del chart |

AC1: **PASS** (restauración, rotación, conflicto y cancelación
ejecutados en clúster o en su superficie real, con negativos).
AC2: **PASS como proceso con huecos**: la puerta por sí sola
no detiene un Service `NodePort`, subjects `Group` ni 2 réplicas
vivas (ejecutado); el doble escritor lo paran el schema del chart
al renderizar y el volumen RWOP en vivo, y cada negativo del gate
reutiliza el rendered positivo variando el snapshot vivo. La ruta
pública expuesta por NetworkPolicy y el error de autorización sí
los detiene la puerta. Los huecos quedan registrados, no
maquillados.

## NOT_RUN y riesgos

- **Code Mode en el pod: NOT_RUN** por construcción: `values-team.yaml`
  deja `codeMode=false`, el Deployment no pasa `--code-mode` a
  `serve-team` y el pod no tiene worker Podman (diagnóstico en vivo:
  `requested:false, reasons:[not_requested]`). El worker de host sí
  se ejercitó contra las copias locales.
- **WebMCP en navegador: NOT_RUN/FAIL de perfil** por ausencia de
  `navigator.modelContext` en el Chromium ejercitado; el bridge
  HTTP sí se ejercitó completo.
- **Cancelación en CLI remota: NOT_RUN acotado** —la CLI remota solo
  expone `create`/`view`/`list` (sin edición ni operación larga
  interrumpible en esta corrida)—; no se afirma que exista ni que
  falte un hueco oculto, solo que no se ejercitó; se declara en vez
  de simularse.
- **MCP stdio y Code Mode contra el pod: NOT_RUN como red** —son
  superficies locales por diseño (HDB-290/HDB-289) y se ejercitaron
  en el host contra las copias sembradas de los mismos proyectos—.
- **Registro OCI externo, Flux real, CNI que aplique NetworkPolicy
  y CSI real (`NodePublish`): NOT_RUN**, igual que en HDB-304
  (solo laboratorio local; la puerta lo declara en cada veredicto).
- **Riesgo para el revisor**: `task_claim` anunciado pero no
  ejecutable en `serve-team` (claims sin componer) y los huecos de
  la puerta (Service, Group/User, réplicas vivas, `envFrom`) son
  hallazgos de esta certificación; su corrección es HDB-337 para la
  puerta y una tarea de producto para los claims, no de este lote.
- Las trazas publicadas están **saneadas**: el check
  `trace_sanitized_scan` escanea el recibo serializado, los comandos
  registrados y los ficheros de evidencia contra los patrones de
  credencial de HDB-302 (Bearer, asignación, PEM, JWT) y contra los
  literales de token sintético de esta corrida —sin hits—. La
  fuente del runner se excluye del escaneo por contener los
  literales sintéticos por diseño (como en HDB-295); ningún
  artefacto emitido los contiene.

## Limpieza (verificada en el recibo y fuera de él)

El runner destruye en `finally`: túneles, `kind delete cluster
--name hdb305`, `podman rm -f hdb305-registry` y los tags locales.
Comprobación independiente tras la pasada: `kind get clusters` sin
ningún clúster, `podman ps --filter name=hdb305` vacío y la red
`kind` de Podman a propósito en pie con 0 contenedores adjuntos
(la comparten otros ensayos).

## Reversión

```sh
git revert --no-edit <commit-evidencia>
```

Borra el arnés, el recibo, la configuración kind de laboratorio y
este README. No toca código de producto (los proyectos del
ejercicio viven y mueren en un temporal y en el clúster efímero).

