# Evidencia HDB-27 (HST-03): autorización en perfil alojado

Matriz adversa de autorización antes de serializar: dos tenants con
títulos, IDs y consultas idénticos a través de las superficies del
perfil alojado, con revocación activa, cursores, caché y exportación.

Reproducir:

```sh
python3 compat/runner/hdb27_receipt.py
```

El runner ejecuta `cargo test -p hodei-boards --test
hosted_authorization`, las suites `api_local` y `workspace`
(paridad local sin puerta) y `cargo fmt --check`, y escribe
`receipt.json` con el veredicto por AC. Ningún caso se marca PASS
sin haberlo ejecutado el propio runner. La corrección de reapertura
de la verificación independiente (criterios 1-6) cubre además
cleanup, project-file, lotes move/reorder/duplicados, lavado de
referencias en MCP alojado y la composición gated del router
workspace, cada ruta con su caso en la suite. La segunda cacería
adversarial (N1-N5) cubre además la escritura de `document-files`
sin oráculo de existencia, la resolución canónica de dueños por
ruta (symlinks en project-file, open-in-editor y `/assets/*`), el
lavado de `documentation[]`, las mutaciones de milestones y
`demote` sobre tareas retenidas, y el texto de las referencias de
duplicados, también cada ruta con su caso en la suite.

## Inventario de superficies (antes → después)

| Superficie | Antes de HDB-27 | Después de HDB-27 |
| --- | --- | --- |
| HTTP alojado de registro (`/work-items`, `/projects`, `/sources`) | Middleware Authz + cuenta verificada (HDB-19) | Sin cambios; el evaluador del middleware pasa a ser el bundle efectivo compartido |
| HTTP alojado de consultas (`/sources/{acc}/{src}/tasks|search|export|events|diagnostics`) | No existía | Nueva: filtro por registro antes de serializar; cursores opacos; SSE revalidado por revisión |
| Vista de tarea única alojada (`/work-items/{acc}/{id}`) | Solo resolvía el HRN | Con servicio alojado: contenido filtrado y referencias a retenidas lavadas |
| API local de compatibilidad (`/api/*`, WebSocket) | Sin identidad (perfil local mono-principal) | Puerta alojada opcional `with_hosted_gate`: Bearer verificado, cuenta del scope, decisión por ruta y filtro por registro en listados, búsqueda, estadísticas, overview, documentos y decisiones; WebSocket revalidado al entregar y por tick. Corrección de reapertura: cleanup preview filtrado por registro (sin conteos de retenidas), `project-file` con decisión del registro dueño antes de leer, lotes (cleanup/execute, move, reorder, duplicados) parciales con cobertura anónima y lavado de referencias/readiness/grafo. Sin puerta: comportamiento idéntico (suites `api_local` y `workspace` en verde) |
| Router workspace (`/workspace/api/*`, `/api/workspace`, `/projects/{id}/...`) | Perfil local sin puerta en composición de librería | Si algún estado se compone gated, la composición cierra todos los estados sin puerta sobre la puerta efectiva y las rutas propias exigen autenticación y decisión por ruta/registro; con `HODEI_BOARDS_HOSTED_MODE` sin autorzador fallan cerradas. Sin puerta ni variable: comportamiento local intacto |
| MCP stdio de proyecto | Sin identidad (local) | En modo alojado (`HODEI_BOARDS_HOSTED_MODE`) se niega fail-closed; el MCP alojado es `interfaces::mcp::call_hosted_tool` |
| MCP alojado de entrada (scope) | Solo resolución de scope | Lecturas (`task_search`, `document_search`, `get_task`, `counts`, `diagnostics`) sobre el servicio compartido, con `get_task` lavado de referencias a retenidas; escrituras autorizadas y denegadas como no compuestas en esta entrada |
| Exportación estática local (`browser export`) | Sin identidad (local) | En modo alojado se niega fail-closed; la exportación alojada es la ruta `.../export` con cobertura anónima |
| CLI local y TUI | Sin identidad (local, propietario del FS) | En modo alojado el binario se niega fail-closed salvo `--help`/`--version`; la TUI consume archivos locales solo en perfil local |
| React/Web del cliente original | Consume la API local | En perfil alojado consume la API local con puerta: el filtro vive en el servidor, nunca en la UI |
| Caché de lectura HDB-21 en disco | Clave por directorio, sin principal | Bypass total en modo alojado (`HODEI_BOARDS_HOSTED_MODE`); la caché alojada vive en memoria con clave cuenta+principal+fuente+revisión de bundle+consulta y purga al publicar |
| Tareas de fondo / CLI remota alojadas | Autenticación + scope (HDB-19) | Sin cambios de contrato; comparten el mismo evaluador cuando se componen con `HostedQueryService` |

## Decisiones clave

- **Dónde vive el filtro:** en los casos de uso alojados
  (`hosted.rs`): cargar scope y corpus desde fuentes confiables
  (registro) fuera del evaluador, decidir por registro con
  `Authorizer::decide` síncrono y sin IO, y solo entonces buscar,
  contar, explicar readiness, exportar o reproducir eventos.
- **Atributos confiables:** cuenta, proyecto y fuente provienen del
  registro (`TrustedScope`). El texto de la tarea (campo proyecto,
  assignee, relaciones, claim) nunca construye atributos ni concede
  permisos; un HRN de tarea no hereda proyecto por su texto.
- **Bundle:** borrador editable ≠ efectivo. `publish()` valida
  revisión, versión de esquema (`boards-authz-1`) y sintaxis Cedar;
  el diagnóstico observable muestra revisión, esquema, cuenta/ámbito
  y conteo de políticas, nunca texto de política. Publicar intercambia
  el evaluador, purga la caché por revisión y deja obsoletos cursores
  y suscripciones de la revisión anterior.
- **Cursores:** opacos `v1.seq.marcaRev.firma`, ligados a secreto de
  proceso, principal, cuenta y revisión efectiva. Reconectar con un
  cursor de otra revisión se rechaza (`StaleRevision`), nunca
  reproduce eventos.
- **Exportación:** solo registros autorizados; las referencias
  (dependencias, padre) a registros retenidos se lavan; la cobertura
  declara parcialidad con conteos anónimos por tipo, sin nombres,
  títulos ni IDs de denegados.
- **Readiness:** se calcula sobre el corpus visible. Una dependencia
  no visible nunca cuenta como resuelta y su ID/título no aparece en
  la explicación (solo un conteo anónimo).
- **Semántica de lotes gated (parcial):** cleanup/execute, move,
  reorder y reparación de duplicados mutan y devuelven solo los
  registros con decisión Write por registro; los demás no se mutan
  ni se nombran, y la respuesta declara `coverage` anónimo
  (`partial` + conteo retenido por tipo, estilo AC4). En reorder un
  primario retenido no mueve nada; en duplicados la huella sigue
  ligando el corpus completo del preview y el plan aplicado se
  reduce a los renombres/movimientos autorizados. El rebalanceo de
  columna de move revierte cualquier escritura colateral sobre
  registros no autorizados desde la foto previa.
- **Project-file:** antes de leer contenido se resuelve el registro
  dueño por ruta relativa (tarea, documento o decisión) y se exige
  su decisión de lectura; sin dueño bajo un directorio de registros
  se falla cerrado y la denegación es un 404 uniforme que no
  confirma existencia ni ruta. La confinación al checkout se
  mantiene después de la decisión.
- **Referencias lavadas:** el lavado común
  (`hosted::scrub_task_references`) quita dependencias/subtareas,
  padre, `missingDependencies`/`blockingDependencies` y nodos/aristas
  del grafo que nombran registros retenidos, en HTTP alojado, MCP
  alojado, exportación y API local gated (lista, detalle, búsqueda,
  overview, estadísticas, borradores y mutaciones de lote). La
  tarea no se da por resuelta: `isBlocked` sigue saliendo del corpus
  visible.
- **Composición workspace:** `workspace_router` deriva la puerta
  efectiva (explícita, del estado de registros o de un estado de
  proyecto) y la adjunta a todo estado compuesto sin puerta; sus
  rutas propias autentican y deciden como el router de proyecto, y
  `record-index` filtra antes de serializar (rawContent incluido).
  Con `HODEI_BOARDS_HOSTED_MODE` y sin autorzador, las rutas de
  registros/listado/proyectos fallan cerradas.
- **Document-files y rutas por path (segunda cacería):** el `PUT`
  y el `open-in-editor` de `/api/document-files` exigen la decisión
  Write sobre el documento dueño resuelto canónicamente antes de
  escribir o lanzar el editor; denegado, inexistente o sin dueño
  bajo los directorios de documentos comparten un 404 uniforme sin
  eco de ruta. Toda ruta gated que lee ficheros por path del
  usuario (`project-file`, su `open-in-editor`, documentos y
  decisiones por id o por fichero, `/assets/*`) canonicaliza la
  ruta real antes de decidir: el dueño se busca por la ruta
  canónica (prefiriendo el fichero real frente a un alias symlink)
  y el canónico debe quedar dentro de los directorios permitidos
  de la ruta; los alias a registros retenidos o fuera del checkout
  son 404 uniforme, y los alias a registros legibles siguen
  funcionando.
- **`documentation[]` lavada:** el scrub común filtra también las
  entradas de `documentation` que nombran documentos retenidos
  (por id gestionado o por ruta bajo `docs/`), conservando las
  visibles y las URL externas, en la API local gated, el MCP
  alojado, la exportación alojada y el HTTP alojado; las respuestas
  de creación y edición de tareas se lavan igual.
- **Milestones y demote con puerta:** renombrar, limpiar o
  reasignar un milestone y el auto-limpieza de referencias al
  demotear solo mutan tareas con Write concedido; las retenidas
  quedan byte-idénticas en disco, los mensajes solo nombran a las
  autorizadas y la respuesta declara cobertura anónima.
- **Duplicados, texto lavado:** en preview y reparación gated los
  tokens de ID retenido también desaparecen del `text` de cada
  referencia (no solo de `ids[]`); un marcador numérico sin forma
  de ID (`#2`) no se confunde con el registro retenido.
- **Caché HDB-21:** sin `HODEI_BOARDS_HOSTED_MODE` la puerta PERF
  local y su evidencia siguen intactas; con la variable, el proceso
  alojado nunca lee la caché en disco por directorio.
- **Journal HDB-22:** no se usa como garantía sobre mutaciones CLI
  (sigue sin componerse en esos flujos); las escrituras alojadas se
  autorizan en el caso de uso/p puerta que las ejecuta.
- **PostgreSQL RLS:** omitido y declarado. No hay despliegue
  PostgreSQL alojado compuesto en este corte y RLS solo reforzaría
  decisiones que ya tomamos por actor/acción/fuente/recurso; nunca
  las sustituiría.

## Límites declarados

- El SSE de eventos de registros del workspace anuncia solo
  `changed` (sin registros) y se gobierna a nivel de fuente; su
  reconexión reautentica por la guardia del router workspace.
- Los adjuntos bajo `/assets/` y los hitos (crear, archivar) se
  gobiernan a nivel de fuente (ReadSource/WriteSource), no por
  registro: no existe tipo HRN de hito ni de adjunto en el esquema
  declarado. Con puerta, `/assets/*` además confina por ruta
  canónica dentro de la carpeta de adjuntos, y las mutaciones de
  hito que tocan tareas (renombrar, limpiar, reasignar) deciden por
  tarea.
- La entrada MCP alojada no compone escrituras: las autoriza y las
  declara no soportadas en esa entrada; las mutaciones alojadas
  entran por la API de compatibilidad con puerta.
- La composición de un servidor binario alojado permanente (con
  authenticator real y bundle cargado de configuración) pertenece a
  OPS-01 (HDB-36); HDB-27 entrega los casos de uso, la puerta y la
  evidencia.
