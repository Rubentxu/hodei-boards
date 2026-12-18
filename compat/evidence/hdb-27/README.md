# Evidencia HDB-27 (HST-03): autorización en perfil alojado

Matriz adversa de autorización antes de serializar: dos tenants con
títulos, IDs y consultas idénticos a través de las superficies del
perfil alojado, con revocación activa, cursores, caché y exportación.

Reproducir:

```sh
python3 compat/runner/hdb27_receipt.py
```

El runner ejecuta `cargo test -p hodei-boards --test
hosted_authorization`, la suite `api_local` (paridad local sin puerta)
y `cargo fmt --check`, y escribe `receipt.json` con el veredicto por
AC. Ningún caso se marca PASS sin haberlo ejecutado el propio runner.

## Inventario de superficies (antes → después)

| Superficie | Antes de HDB-27 | Después de HDB-27 |
| --- | --- | --- |
| HTTP alojado de registro (`/work-items`, `/projects`, `/sources`) | Middleware Authz + cuenta verificada (HDB-19) | Sin cambios; el evaluador del middleware pasa a ser el bundle efectivo compartido |
| HTTP alojado de consultas (`/sources/{acc}/{src}/tasks|search|export|events|diagnostics`) | No existía | Nueva: filtro por registro antes de serializar; cursores opacos; SSE revalidado por revisión |
| Vista de tarea única alojada (`/work-items/{acc}/{id}`) | Solo resolvía el HRN | Con servicio alojado: contenido filtrado y referencias a retenidas lavadas |
| API local de compatibilidad (`/api/*`, WebSocket) | Sin identidad (perfil local mono-principal) | Puerta alojada opcional `with_hosted_gate`: Bearer verificado, cuenta del scope, decisión por ruta y filtro por registro en listados, búsqueda, estadísticas, overview, documentos y decisiones; WebSocket revalidado al entregar y por tick. Sin puerta: comportamiento idéntico (suite `api_local` en verde) |
| MCP stdio de proyecto | Sin identidad (local) | En modo alojado (`HODEI_BOARDS_HOSTED_MODE`) se niega fail-closed; el MCP alojado es `interfaces::mcp::call_hosted_tool` |
| MCP alojado de entrada (scope) | Solo resolución de scope | Lecturas (`task_search`, `document_search`, `get_task`, `counts`, `diagnostics`) sobre el servicio compartido; escrituras autorizadas y denegadas como no compuestas en esta entrada |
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

- El router workspace (`/projects/{id}/...` con SSE de registros) y
  el snapshot de overview sin registros en modo workspace conservan
  el perfil local: la puerta alojada cubre el router de proyecto
  único. Componer la puerta en modo workspace queda para una
  continuación, no se filtra en silencio.
- Los adjuntos bajo `/assets/` y los hitos se gobiernan a nivel de
  fuente (ReadSource/WriteSource), no por registro: no existe tipo
  HRN de hito ni de adjunto en el esquema declarado.
- La entrada MCP alojada no compone escrituras: las autoriza y las
  declara no soportadas en esa entrada; las mutaciones alojadas
  entran por la API de compatibilidad con puerta.
- La composición de un servidor binario alojado permanente (con
  authenticator real y bundle cargado de configuración) pertenece a
  OPS-01 (HDB-36); HDB-27 entrega los casos de uso, la puerta y la
  evidencia.
