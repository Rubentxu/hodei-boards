# SDK de TypeScript (HDB-90 / DIST-API2)

Cliente generado desde los contratos comunes del producto: el
catálogo de capacidades de API1 (`capabilities::catalog()`) y los
schemas fijados de MCP (`assets/mcp/tools.json`). No se mantiene a
mano: `generated/boards.ts` lo produce
`crates/hodei-boards/src/typescript.rs` y la prueba de drift en
`tests/sdk_journey.rs` compara el fichero byte a byte.

## Piezas

- `generated/boards.ts` — manifiesto de capacidades, constantes
  de versión (`CATALOG_SCHEMA_VERSION`,
  `PROPOSALS_SCHEMA_VERSION`, `SYNC_POLICY_SCHEMA_VERSION`), la
  taxonomía de errores tipados y una interfaz de entrada por
  capacidad (`TaskNextInput`, `SyncRunInput`, `ChangePreviewInput`,
  …), incluidos los tipos de documentos de propuestas de cambio
  (preview, recibos por elemento y conflictos).
- `client.ts` — runtime fino y escrito a mano: traduce las
  llamadas a invocaciones de la CLI existente y los documentos
  JSON y fallos a `BoardsError` con código estable. No reproduce
  reglas de permisos, merge ni selección: las invoca.
- `example.ts` — recorrido compilado: descubre el destino del
  proyecto, negocia la versión del catálogo, reserva el siguiente
  trabajo y obtiene su cápsula de contexto.
- `remote.ts` — transporte de equipo (HDB-294 / KUBE-24):
  cliente asíncrono contra `serve-team` para consumidores sin
  binario local. Reutiliza los perfiles de usuario de HDB-287
  (servidor + proyecto, solo-digest en fichero 0600, token en el
  secret store del sistema o en la variable que el perfil nombra)
  y los códigos tipados `REMOTE_*` del cliente Rust. El transporte
  local de `client.ts` queda intacto.
- `recipe.ts` — receta versionada (HDB-102 / DIST-RCP1): agrupa
  hallazgos ya autorizados en una propuesta revisable para un
  proyecto explícito. Exige versión de catálogo, proyecto, actor
  y hallazgos explícitos; detiene la receta con
  `CAPABILITY_UNAVAILABLE` y su motivo si falta una capacidad
  requerida, y nunca escribe fuera de la propuesta confirmada
  del servidor. Confirmar dos veces la misma propuesta devuelve
  el mismo lote y los mismos recibos.

## Destino y versión

- Un destino ambiguo (varios proyectos contienen el directorio y
  ninguno está seleccionado) se rechaza con
  `AMBIGUOUS_DESTINATION` y la lista de candidatos antes de
  escribir nada: lo comprueban la fachada Rust
  (`resolve_destination`/`open_destination` en `task_changes.rs`)
  y el método `explainDestination` del cliente.
- Una versión de catálogo no soportada se rechaza con
  `INCOMPATIBLE_VERSION`: nunca hay degradación silenciosa.

## Transporte remoto de equipo (HDB-294)

`RemoteBoardsClient` opera contra un `serve-team` sin ejecutar
ningún binario local. Se construye desde el mismo fichero de
perfiles que escribe `hodei-boards remote login` (ruta por
`profilesPath` o `HODEI_BOARDS_REMOTE_PROFILES`), desde un perfil
explícito, o desde coordenadas directas
(`server`/`account`/`source`/`projectId`):

```ts
import { RemoteBoardsClient } from "hodei-boards-sdk/remote";

const remote = new RemoteBoardsClient({ profilesPath });
const task = await remote.viewTask("TASK-1"); // trae revision
const updated = await remote.editTask(
  "TASK-1",
  { status: "In Progress" },
  { expectedRevision: task.revision },
);
```

- Credenciales: el SDK no lee el secret store del sistema
  operativo (eso queda con el login de la CLI); un perfil `store` se
  resuelve con el override en tiempo de ejecución
  `HODEI_BOARDS_REMOTE_TOKEN`, uno `env` con la variable que el
  perfil nombra, y cualquier consumidor puede inyectar
  `token`/`tokenEnv`/`tokenProvider`. Sin credencial disponible:
  `REMOTE_CREDENTIAL_REQUIRED` con el remedio, nunca un formato
  paralelo. La verificación TLS está siempre activa; `caCert`
  (PEM) fija el ancla para servidores loopback autofirmados.
- Descubrimiento versionado (HDB-387): `fetchRemoteDiscovery`
  consulta `GET /.well-known/hodei-boards`; sin token no envía
  credencial alguna y el documento no enumera espacios, y con
  token solo nombra los espacios autorizados para esa identidad.
  Un servidor anterior sin descubrimiento se reporta como
  `{ kind: "legacy" }` y conserva el login explícito por sonda;
  `RemoteBoardsClient.discover()` es la variante autenticada.
  Un documento no autenticado que enumere espacios, o con
  versión de esquema/protocolo no soportada, se rechaza tipado
  sin confiar en su lista.
- Errores tipados: los mismos `REMOTE_*` del CLI
  (`REMOTE_UNAUTHENTICATED`, `REMOTE_FORBIDDEN`,
  `REMOTE_NOT_FOUND`, `REMOTE_CONFLICT`, `REMOTE_SERVER_ERROR`,
  `REMOTE_NETWORK`, `REMOTE_TLS`,
  `REMOTE_PROTOCOL_INCOMPATIBLE`, `REMOTE_DESTINATION_MISMATCH`,
  `REMOTE_NO_PROFILE`,
  `REMOTE_INVALID_PROFILE`, `REMOTE_INVALID_INPUT`,
  `REMOTE_CREDENTIAL_REQUIRED`), con `httpStatus` y el texto del
  servidor redactado (el token nunca llega al mensaje).
- Cancelación: cada operación acepta `{ signal }` (AbortSignal).
  Antes de empezar o en vuelo, el fallo es `BoardsError` con
  código `CANCELLED`, distinguible de cualquier rechazo del
  servidor. En el transporte local síncrono la señal se honra
  antes de lanzar el proceso (no puede interrumpir un
  `spawnSync` ya en curso); la lectura asíncrona acotada
  (`CliTransport.runAsync` y los métodos `*Async` del cliente,
  HDB-348) sí cancela en vuelo: termina el proceso, destruye
  sus tuberías y solo rechaza tras su cierre, sin dejar
  procesos ni descriptores abiertos.

- Tamaño de respuesta (HDB-348): el transporte local admite
  por defecto 16 MiB (`DEFAULT_MAX_RESPONSE_BYTES`, stdout más
  stderr combinados), suficiente para el detalle de
  1.201.390 bytes y la lista de 1.975.727 bytes verificados
  contra la CLI con JSON idéntico. El límite se puede fijar
  por transporte o por llamada (`maxResponseBytes`, entero
  entre 1 y 1 GiB; exactamente el límite cabe, uno más no).
  Al rebasarlo, el fallo es `RESPONSE_TOO_LARGE` con
  `limitBytes`/`receivedBytes`: nunca un diagnóstico de
  reinstalación, y la operación jamás se repite
  automáticamente (si escribe estado, releer antes de
  repetirla). Un ejecutable ausente sigue siendo
  `CLI_NOT_FOUND`, distinguible de tamaño y de cancelación.
- Paginación de la lista de tareas (HDB-348): `listTasks` y su
  gemelo asíncrono `listTasksAsync` aceptan un segundo parámetro
  opcional `{ maxCount, skip }` (junto a `signal` y
  `maxResponseBytes`) y delegan la ventana real de la CLI,
  `--max-count`/`--skip`, aplicada tras filtrar y ordenar:

  ```ts
  const first = client.listTasks({}, { maxCount: 2 });
  // first.nextSkip === 2 mientras queden paginas (null al final)
  const second = await client.listTasksAsync({}, { maxCount: 2, skip: 2 });
  ```

  Sin opciones la invocación es exactamente `task list --json`,
  como antes. El documento devuelto es el de la CLI sin tocar:
  `total` y `nextSkip` solo aparecen cuando la ventana recorta
  el resultado (`nextSkip` es el desplazamiento de la página
  siguiente, o `null` si ya no hay otra página); sin recorte,
  ambos campos están ausentes. La vía declarativa acepta lo
  mismo en el payload: `executeDeclarative({ op: "task.list",
  payload: { maxCount: 2, skip: 2 } })`. Valores inválidos
  (`maxCount` no entero positivo, `skip` no entero no negativo)
  fallan con `INVALID_INPUT` antes de invocar la CLI.
  `--limit`/`--skip` no es el contrato de ventana: `--limit`
  trunca la lista antes de paginar y colapsa el `total`
  (verificado contra la CLI real), así que el SDK nunca lo emite
  para paginar.
- Conflictos: `editTask` exige `expectedRevision` y emite
  exactamente un PUT. Si la revisión está obsoleta, el servidor
  responde 409 `TASK_CHANGED`; el SDK relee el registro (solo
  lectura) y lanza `REMOTE_CONFLICT` con `currentRevision`,
  `expectedRevision` y `retriable: false`, sin reintentar jamás
  la mutación. El reintento queda en el llamante: releer y
  repetir con la revisión fresca. `retryEditTask` es la única
  ayuda de reintento, exige opt-in explícito por llamada, relee
  antes de cada intento y rechaza las ediciones no idempotentes
  (apéndices de comentarios, evidencias o criterios:
  `commentsAppend`, `addAcceptanceCriteria`, …) antes de enviar
  nada, porque repetirlas duplicaría estado.

Evidencia reproducible contra un `serve-team` real en loopback
(lectura, cambio condicional, reintento comprobado, conflicto
obsoleto con conteo de escrituras y corpus intacto, más los
negativos de credencial falsificada, cancelación y servidor
caído):

```sh
cargo build -p hodei-boards   # binario de serve-team
npm run build                 # dist/ del SDK
HODEI_BOARDS_BIN=/abs/target/debug/hodei-boards node remote.e2e.mjs
```

## Confirmación vinculada

Preview y confirmación van unidas por el token de preview
(actor, ámbito, revisiones esperadas y claims): confirmar sobre
una revisión movida se rechaza por elemento con `TASK_CHANGED`
y conserva el candidato, igual en CLI, MCP y SDK.

## Compilar y ejecutar

Requiere Node 24.21.x (`engines.node` fijado en el manifiesto:
`>=24.21.0 <25.0.0`) y TypeScript 7.0.2 exacto (fijado en
`devDependencies`; `tsc --version` debe responder
`Version 7.0.2`). Sin dependencias npm en tiempo de ejecución.
Los tipos de Node se declaran en `node-shims.d.ts` para poder
compilar sin `@types/node`.

```sh
tsc -p tsconfig.json          # compila a dist/
node dist/example.js <raíz-del-proyecto>
node dist/example.js --check-destination <dir>
HODEI_BOARDS_BIN=/ruta/hodei-boards node dist/example.js <raíz>
```

Los tipos de Node se declaran en `node-shims.d.ts` para poder
compilar sin `@types/node`.

## Consumo externo: tarball npm (HDB-284/KUBE-08)

El paquete `hodei-boards-sdk` (propietario declarado: Rubentxu,
licencia MIT) se distribuye como tarball npm generado desde la
lista blanca `files` del manifiesto: solo `dist/` compilado
(`index`, `client`, `recipe`, `remote`, `generated/boards`, con sus
`.d.ts`), más `README.md`, `LICENSE` y `package.json`, que npm
incluye siempre. Nunca viajan fuentes `.ts`, pruebas, fixtures,
secretos ni rutas locales del desarrollador, y el manifiesto no
declara ningún script de instalación: instalar el tarball no
ejecuta nada en el consumidor.

Comando reproducible (versiones fijadas, resultado
positivo/negativo, recibo JSON sin rutas absolutas):

```sh
python3 scripts/npm_pack_check.py            # desde la raíz del repo
# o, dentro de este directorio: npm run pack:check
python3 scripts/npm_pack_check.py --check-only   # solo precondiciones
```

El carril comprueba Node/npm/TypeScript contra los pines,
compila desde cero, empaqueta con `npm pack`, inspecciona el
tarball (lista exacta, sin secretos ni rutas absolutas), lo
instala offline en un consumidor limpio y compila un ejemplo
mínimo con `tsc --strict` contra los tipos exportados. Un
`npm pack` directo también funciona: su `prepack` compila antes
de empaquetar (eso solo corre en el productor, nunca al
instalar el tarball).

Instalación offline en un proyecto consumidor (sin registro):

```sh
npm install --offline --no-audit --no-fund --engine-strict ./hodei-boards-sdk-0.1.0.tgz
```

```ts
import {
  BoardsClient,
  CliTransport,
  CAPABILITIES,
  CATALOG_SCHEMA_VERSION,
} from "hodei-boards-sdk";
import type { RecipePreviewCall } from "hodei-boards-sdk/recipe";

const client = new BoardsClient(new CliTransport("hodei-boards"), ".");
const version: number = CATALOG_SCHEMA_VERSION;
const ids: string[] = CAPABILITIES.map((entry) => entry.id);
```

Diagnósticos accionables (nunca escritura silenciosa):

- Sin el binario `hodei-boards` accesible: `BoardsError` con
  código `CLI_NOT_FOUND`, la ruta intentada y el remedio
  (instalar la CLI o fijar `HODEI_BOARDS_BIN`); el ejemplo sale
  con código 3. Otro fallo de arranque del proceso se reporta
  como `CLI_ERROR` con el detalle del sistema operativo.
- Respuesta por encima del límite admitido: `BoardsError` con
  código `RESPONSE_TOO_LARGE`, `limitBytes` y `receivedBytes`
  (HDB-348); estrechar la consulta o subir `maxResponseBytes`.
  Nunca lleva el remedio de reinstalación ni repite la
  operación.
- Versión de catálogo no soportada: `INCOMPATIBLE_VERSION` con
  la versión soportada, antes de tocar el transporte.
- Node fuera de `engines.node`: npm lo rechaza con
  `Unsupported engine` (Required/Actual) cuando el consumidor
  instala con `--engine-strict`; en el productor, el carril
  aborta con `node-version-incompatible`,
  `typescript-version-mismatch` o `tsc-missing`, siempre con
  el remedio en el mensaje y salida 1.

Reserva del nombre y publicación: queda preparada y pendiente
de la persona propietaria; no se ha publicado nada. En npm el
nombre sin ámbito se reserva en la primera publicación de la
cuenta propietaria, así que el paso humano es exactamente:

```sh
npm login                                # cuenta propietaria del nombre
npm whoami                               # debe responder esa cuenta
npm view hodei-boards-sdk version        # E404 = libre; si devuelve versión, parar
npm publish hodei-boards-sdk-0.1.0.tgz --access public
```

## Regenerar el cliente

```sh
HDB90_UPDATE_SDK=1 cargo test -p hodei-boards --test sdk_journey generated_typescript
```

## Límites declarados

- `pull`/`resolve`/`publish` de propuestas (SYN3) no tienen
  handler en CLI ni MCP, solo en la biblioteca Rust; por eso no
  se catalogan ni se exponen en el SDK. La sincronización
  (`sync.run`, SYN5) sí está catalogada y expone sus
  disposiciones por elemento.
- `task.next` y `sync.run` son capacidades solo-CLI: el SDK las
  opera por transporte CLI. La paridad CLI/MCP/SDK demostrada en
  las pruebas usa el caso de preview obsoleta, presente en las
  tres superficies.
