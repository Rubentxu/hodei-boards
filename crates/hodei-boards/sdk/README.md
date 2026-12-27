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

Requiere `tsc` (TypeScript) y Node.js; sin dependencias npm.

```sh
tsc -p tsconfig.json          # compila a dist/
node dist/example.js <raíz-del-proyecto>
node dist/example.js --check-destination <dir>
HODEI_BOARDS_BIN=/ruta/hodei-boards node dist/example.js <raíz>
```

Los tipos de Node se declaran en `node-shims.d.ts` para poder
compilar sin `@types/node`.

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
