# HDB-298 — Certificar un recorrido local entre interfaces (KUBE-16)

## Qué se certifica

Sobre el lote construido en esta corrida, dos proyectos homónimos
(mismo `project_name` «Same Name», rutas distintas, misma tarea
`TASK-1`, centinelas distintos) y dos agentes (procesos MCP stdio
independientes, uno por proyecto) recorren crear, reservar,
editar, documentar (nota/comentario) y recuperar. La misma tarea
de A se opera por las cuatro interfaces: CLI crea y reserva; MCP
lee y edita; el SDK empaquetado lee; la GUI web lee y edita. Se
comparan resultado durable, revisión (SHA-256 de los bytes del
fichero de tarea, el mismo valor que ligan `--expected-revision`
y `expectedRevision` y que la cápsula del SDK reporta),
conflicto real (edición obsoleta rechazada sin perder la ganadora)
y reintento de la misma operación (sin duplicados ni cambio de
revisión). WebMCP y Code Mode se registran explícitamente por
perfil (AC2).

## Lote ejercitado (exacto)

- Binario: `hodei-boards 0.1.0 (revision 9366d9492153, profile
  debug)`, construido en serie con `CARGO_BUILD_JOBS=2 cargo build
  -p hodei-boards -j2 --bin hodei-boards` y
  `CARGO_TARGET_DIR=<worktree>/target`; SHA-256
  `d2eba40408d35e252993924e5b16cfd29cd64270fd02478b8815deb88929d65c`
  (207587800 bytes). Árbol base `9366d9492153e4c615c49262777e6bb907f29d95`.
- Referencia de staging HDB-296 (declarada, no re-descargada):
  fuente `7b0ba2811caa3441afa54047b82d98dcd2a80153`, índice
  `sha256:c790245e3424b72acef90af1ee59976c2cfce7c706c9935e957f1b3eedb2fe4a`;
  artefactos package `3aa1805da6d6ee70a6f4a029cd1e744134b0c145c62e791fc55ddec1138fc086`,
  sdk `99603b668f07494fa1926fcbffe0addae375136afbf1bd70fa8955f6052e0a0b`,
  chart `99c2fd03d53a137a2aa85cd0b8a42725d236bcca6d99090fc796ae58041e3a72`,
  oci `07f25acee93af6d905a2a7c0a1c9cd3236124002f1f71a4e063412a84ecc9d3b`.
  La candidata no se re-descargó en esta corrida: el registro
  efímero `registry:2` de aquel ejercicio ya no existe (contenedor
  `hdb296-reg-*` en `exited`, montajes en `/tmp` retirados).
- SDK: tarball `hodei-boards-sdk-0.1.0.tgz` empaquetado en la
  corrida (Node v24.21.0, TypeScript 7.0.2, `npm pack`
  `--ignore-scripts` tras `tsc`, instalado offline con
  `--engine-strict` en un consumidor limpio). Su SHA-256 es
  `99603b668f07494fa1926fcbffe0addae375136afbf1bd70fa8955f6052e0a0b`:
  **idéntico al blob SDK de la candidata de staging HDB-296**, así
  que la pieza SDK ejercitada es byte a byte la del lote.

## Comando reproducible (sin secretos)

```sh
CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR=$PWD/target cargo build -p hodei-boards -j2 --bin hodei-boards
python3 compat/evidence/hdb-298/run_cross_interface_exercise.py
```

El arnés crea ambos proyectos en un temporal, levanta dos
procesos MCP, el servidor `browser` de A, Chromium headless de
Playwright y el worker `code-mode-worker`; al terminar mata todo
lo que levantó y deja `receipt.json` (comandos exactos, versiones,
digests, tabla y veredictos) junto a este README. Capturas GUI en
`screenshots/` (la del panel tras la edición web muestra el
título nuevo, la descripción escrita por MCP y la reserva de
`agente-a` generación 1). Código de salida: 0 si el arnés
completó y ningún check núcleo falló (el FAIL del perfil WebMCP
es un veredicto registrado, no un fallo del arnés); 1 si un check
núcleo falló; 2 si falta un prerrequisito.

Resultado de la corrida registrada: **49/49 checks PASS**;
`MemAvailable` antes de la corrida: 72979992 kB (≫ 20 GiB).

## Recorrido por interfaz

| Etapa | Qué pasa de verdad |
| --- | --- |
| CLI (A) | `init`, `task create` (centinela A), `task claim --actor agente-a` (generación 1; `observedRevision` == SHA del fichero) |
| MCP agente-b (B) | proceso stdio propio: `task_create`, `task_claim`, `task_edit` (título), comentario «documento MCP-B», relectura sin centinela de A; negativo: `agente-a` no puede reservar B (contención) |
| MCP agente-a (A) | `task_view` de la tarea creada por CLI (sin fuga de B), `task_edit` de descripción ligada a `expectedRevision`, comentario «documento MCP-A»; CLI relee y confirma lo durable |
| SDK (A) | tarball instalado offline; `explainDestination` == raíz exacta de A, `capabilities.discover`, `task.view` declarativo y `context.capsule` con la revisión SHA-256 idéntica a la del fichero; sin transporte falso |
| Web/GUI (A) | `browser` de A + Chromium Playwright: lectura en `/tasks` y panel, edición del título en la GUI (Edit + Ctrl+S) verificada por API y CLI |
| Conflicto | CLI gana con `expectedRevision` vigente; la edición MCP obsoleta y el `PUT` web obsoleto (409 `TASK_CHANGED`) se rechazan sin tocar la revisión; en SDK, un `apply` sobre preview ya movida responde `TASK_CHANGED` por ítem y la edición externa queda intacta |
| Reintento | la misma operación (añadir «nota-reintento-hdb298»), ligada a la revisión ya consumida, se reintenta por CLI, MCP y web: rechazada, una sola nota, SHA estable. En SDK, el doble `changeApply` del mismo token no cambia la revisión |
| Code Mode | worker HDB-289 real (ping `ready:true`, imagen fijada por digest): recetas sobre A y B emiten título y descripción de **su** proyecto; auditoría durable (2 líneas) y limpieza de contenedor verificada |
| Reinicio | tras matar MCPs, servidor web y worker: CLI, un MCP fresco, el SDK y un servidor web fresco releen el contenido final idéntico en A y B |

Contenido final: A = título «Tarea homonima web HDB298»,
descripción «Descripcion final SDK HDB298», comentarios
«documento MCP-A HDB298» y «nota-reintento-hdb298» (una vez);
B = título «Tarea homonima B» con su centinela y su único
comentario. Revisiones finales distintas; ningún centinela cruza.

## Tabla comparativa (extracto del recibo)

| Interfaz | Durable | Revisión | Conflicto | Reintento |
| --- | --- | --- | --- | --- |
| CLI | PASS | PASS (= SHA256 fichero) | PASS (ganadora ligada) | PASS (stale, 1 nota) |
| MCP | PASS | PASS (bound por expectedRevision) | PASS (stale rechazado) | PASS (sin duplicar) |
| SDK | PASS | PASS (cápsula == SHA256) | PASS (`TASK_CHANGED`) | PASS (doble apply estable) |
| Web | PASS (GUI) | PASS | PASS (409) | PASS (409, sin duplicar) |

## Veredictos por perfil (AC2)

| Perfil | Veredicto | Base |
| --- | --- | --- |
| CLI | **PASS** | crear/reservar/conflicto/reintento reales y durables |
| MCP | **PASS** | dos agentes stdio independientes; cliente JSON-RPC sintético declarado |
| SDK | **PASS** | tarball idéntico al del lote, instalado offline; `CliTransport` real, sin mocks |
| Web | **PASS** | GUI Chromium real: lectura y edición verificadas durables |
| WebMCP | **FAIL (bloqueante solo para este perfil)** | el bridge de servidor `GET /api/webmcp/tools` responde 200, pero en este Chromium (160.0.8195.19) `navigator.modelContext` está ausente (`present:false`): capacidad anunciada **sin ejecución** posible; según AC2 el perfil no se aprueba |
| CodeMode | **PASS** | worker real con recetas ejecutadas sobre A y B y auditoría durable; el sandbox es de solo lectura por diseño (sin escritura en el proyecto), así que su efecto durable es la salida verificada + el registro de auditoría, no una escritura |

AC1: **PASS**. AC2: **PASS** como regla aplicada: el recibo deja
los seis veredictos explícitos y ningún perfil con operación
simulada, proyecto equivocado o capacidad sin ejecutar se marca
aprobado.

## NOT_RUN y riesgos

- Re-descarga/republicación de la candidata de staging HDB-296:
  **NOT_RUN** (registro efímero ausente; digests declarados arriba).
- Clientes MCP reales de terceros (Claude/Cursor/VS Code):
  **NOT_RUN**; cliente JSON-RPC stdio sintético propio, declarado.
- Ejecución WebMCP en navegador: **NOT_RUN** por ausencia de
  `navigator.modelContext` en Chromium estable (perfil FAIL).
- Escritura en el proyecto desde Code Mode: imposible por diseño
  del sandbox (sin montajes); no se anuncia como capacidad.
- Riesgo observado: el SDK declarativo `task.edit` empuja `--json`
  a un CLI que no lo acepta en `edit`/`create` (sonda manual);
  la escritura SDK certificada usa `change.preview`/`change.apply`,
  la ruta de confirmación vinculada documentada. Queda como
  hallazgo, no se corrige aquí.

## Reversión

```sh
git revert --no-edit <commit-evidencia>
```

Borra el arnés, el recibo, las capturas y este README. No toca
código de producto ni datos de ningún proyecto (los proyectos del
ejercicio viven y mueren en un temporal).
