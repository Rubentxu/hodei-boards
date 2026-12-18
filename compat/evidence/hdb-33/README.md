# HDB-33 (HST-05) — Aislamiento alojado de contenido hostil

Evidencia: `receipt.json` (generado por `compat/runner/hdb33_receipt.py`).
La diferencia de callbacks entre perfil local compatible y alojado
también está declarada en `compat/evidence/hdb-28/manifest.json` y
`matrix.json` (`politica_alojada_hdb33`), sin tocar denominadores
de paridad.

## Diseño (fail-closed, solo perfil alojado)

- **Callbacks**: el local conserva `onStatusChange` (`sh -c`), hooks
  Git, editor configurado y evidence `--run` (paridad PAR-07). El
  alojado los niega en cada ruta: `CallbackProfile::Hosted` no
  spawnea, `execute_command_with_profile(Hosted)` devuelve
  `Blocked`, `commit_files_hosted` no corre ningún hook,
  `open-in-editor` alojado responde 403 antes de resolver el editor
  y la escritura de evidence alojada sigue 503.
- **Rutas**: lecturas alojadas ya canonicalizaban (HDB-27). Ahora
  también las escrituras: `confine_write`/`dir_within_root` en
  documentos alojados y confinamiento del almacén `.evidence`
  (directorio, fichero y lock nunca siguen symlinks plantados).
- **Cuotas** (`HostedLimits`/`TenantQuota`, por cuenta verificada):
  peticiones/ventana, concurrencia (permit RAII: cancelar libera),
  payload e indexación por operación y acumulada. Rechazos limpios
  (413/429) sin efecto parcial; el local no las impone.
- **Render**: CSP estricta solo en alojado, escape de `</script`
  en la exportación y renderer Markdown seguro (sin
  scripts/handlers/`javascript:`/`data:`). El texto de tarea es
  dato: no concede permisos ni ejecuta nada.
- **Auditoría**: actor verificado o `unauthenticated`, operación,
  fuente, revisión de política y resultado en denegaciones de
  cuota/traversal/callback y cancelaciones, sin credenciales ni
  payloads. El outbox pendiente no es entregado hasta el drain.

## Corrección de la verificación adversarial (P1/P2/P3)

La verificación adversarial sobre `e20cf2c` reprodujo dos escapes
que el recibo 29/29 no cubría y una observación menor:

- **P1 — Escape por el directorio del store de tareas.** Con
  `backlog/tasks` sustituido por un symlink a un directorio
  exterior, GET devolvía el marcador exterior (200), PUT
  reescribía el fichero exterior y POST creaba fuera (201): la
  carga y la mutación seguían `file_path` sin confinamiento.
  Corrección en tres capas, solo con puerta alojada:
  1. El guard alojado canonicaliza la **familia completa del
     store** (`tasks`, `archive/tasks`, `drafts`,
     `archive/drafts`, `milestones`, `archive/milestones`,
     `.locks` y `.locks/create`) contra la raíz canónica del
     proyecto (`dir_confined_or_creatable`): un directorio
     existente debe canonicalizar dentro; uno ausente solo pasa
     si puede crearse dentro. Si alguno escapa, toda ruta
     `/api/` alojada de esa fuente responde el **404 uniforme**
     `Not Found` (con auditoría `traversal_denied`) antes de que
     ningún handler cargue, escriba o adquiera locks a través
     del symlink — sin marcador en ninguna respuesta, ni
     parcial, y sin crear nada fuera.
  2. **Fichero individual**: una tarea (o draft, o milestone)
     cuyo propio fichero es un symlink nunca supera el filtro
     de visibles alojado, y toda escritura de tarea/milestone
     pasa antes por `confine_write` sobre el destino (mismo
     seam que documentos): el enlace plantado y su objetivo
     exterior quedan intactos byte a byte. `POST /api/tasks` y
     `POST /api/milestones` además rechazan cuando el directorio
     contiene algún fichero symlink plantado.
  3. El loader de corpus alojado (`FilesystemCorpusLoader`)
     aplica el mismo confinamiento a sus directorios y descarta
     tareas con fichero symlink antes de construir el corpus.
  Las rutas de claims/evidencia comparten el seam:
  `claim_route_load` niega con 404 de tarea ausente cuando el
  store o los locks escapan, y la lectura de evidencia exige
  `.evidence` confinado. Los subdirectorios de lock por tarea o
  registro viven bajo `.locks` confinado; un symlink plantado a
  ese nivel más profundo lo rechaza la propia adquisición del
  lock por contención, nunca lo sigue.
  En el perfil local sin puerta no cambia nada: el mismo
  checkout con symlinks legítimos sigue leyendo, editando y
  creando a través del enlace como antes (caso centinela
  `ac2_local_task_store_symlink_still_works`).
- **P2 — Cuota de payload solo por cabecera.** El payload de
  512 B con límite 64 enviado chunked (sin `Content-Length`)
  devolvía 201 y escribía. Corrección: en ambos guards alojados
  la cuota se cobra sobre los **bytes reales del cuerpo** —
  si la cabecera declara un exceso se rechaza sin leer; en
  cualquier otro caso el cuerpo se lee con tope
  (`read_bounded_body`, memoria acotada al límite más un frame)
  y se cobra el tamaño leído antes de ejecutar el handler. Al
  exceder: 413 `payload_too_large`, cero escritura. Auditoría
  de cabeceras en el resto del servidor: los dos únicos sitios
  que miraban `Content-Length` eran estos guards; no queda
  ningún otro chequeo basado solo en cabeceras.
- **P3 — Rechazos del guard sin CSP.** `hosted_rejection`
  añade ahora las cabeceras de seguridad alojadas (CSP,
  `nosniff`, `referrer-policy`) y todos los rechazos alojados
  de ambos guards pasan por ella. El cargo de indexación
  post-carga/solo-visible queda como observación declarada
  (sin tocar en esta ola): la cuota de indexación se cobra
  tras la carga del corpus visible y no se persigue aquí.

## Límites declarados

- Sin sandbox remoto genérico dentro de Boards.
- El bundle React embebido renderiza Markdown en cliente; el
  alojado mitiga con CSP estricta, no reescribe el bundle.
- Contadores de cuota en proceso por gate (frontera de despliegue
  alojada compuesta aquí); sin almacén durable multiproceseo.
- La carga del corpus camina la raíz de fuente confiable del
  registro; los escapes por symlink se niegan en las costuras de
  lectura/escritura alojadas y almacenes probados aquí.
