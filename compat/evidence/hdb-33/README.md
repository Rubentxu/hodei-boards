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

## Límites declarados

- Sin sandbox remoto genérico dentro de Boards.
- El bundle React embebido renderiza Markdown en cliente; el
  alojado mitiga con CSP estricta, no reescribe el bundle.
- Contadores de cuota en proceso por gate (frontera de despliegue
  alojada compuesta aquí); sin almacén durable multiproceseo.
- La carga del corpus camina la raíz de fuente confiable del
  registro; los escapes por symlink se niegan en las costuras de
  lectura/escritura alojadas y almacenes probados aquí.
