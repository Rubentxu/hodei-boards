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
(`index`, `client`, `recipe`, `generated/boards`, con sus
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
