# HDB-32 (HST-04) — Federación de fuentes con revisión y cobertura visibles

Evidencia: `receipt.json`, generado por
`compat/runner/hdb32_receipt.py` sobre un HEAD limpio de la rama de trabajo.

## Diseño

- **Contratos puros** (`crates/hodei-boards-core/src/federation.rs`):
  identidad global cualificada por fuente, revisiones tipadas que distinguen
  SHA de Git de generaciones de proveedor, antigüedad, cobertura, decisión de
  invalidación de índice, comprobación de ref propietaria, navegación de
  proyecto (solo el repositorio de planificación es editable) y referencias
  externas por contrato de producto propietario.
- **Servicio** (`crates/hodei-boards/src/federation.rs`): puerto
  `FederationSourceAdapter`, `LocalGitSourceAdapter` sobre proyectos
  Backlog con Git real, índice derivado por cuenta/fuente que se invalida por
  revisión o digest de contenido, consulta federada no atómica con reporte
  por proveedor y redacción de fuentes denegadas, reconstrucción del índice
  sin efectos y enrutado de ediciones condicionales a la fuente propietaria.
- **Interfaz HTTP alojada** (`crates/hodei-boards/src/interfaces/http.rs`):
  - `GET /projects/{account}/{project}/federation`
  - `POST /projects/{account}/{project}/federation/rebuild`
  - `PATCH /sources/{account}/{source}/items/{item}` con
    `expectedRevision` (y opcionalmente `expectedFileRevision`)
  - La autorización de ruta se decide sobre el proyecto o la fuente y el caso
    de uso reevalúa lectura/escritura por fuente y por tarea con el mismo
    evaluador.

## Cobertura por AC

- AC1: `ac1_two_sources_same_visible_id_have_distinct_global_ids_and_owner_edit_only_touches_owner`
  y la prueba pura de identidad global.
- AC2: `ac2_failures_permission_and_limits_report_partial_or_unknown_coverage_without_false_absence`
  cubre fallo, permiso denegado (tanto por proveedor como por autorización de
  fuente con redacción) y límite agotado, además de cobertura desconocida
  cuando ninguna fuente responde.
- AC3: `ac3_external_change_invalidates_index_and_advanced_ref_conflicts_before_overwrite`
  cubre commit externo, edición sin commit, conflicto recuperable de ref,
  conflicto recuperable de `fileRevision` (`stale_file_revision`) que
  preserva la edición humana sin commit y reintento con revisión refrescada.
- AC4: `ac4_clear_and_rebuild_index_recovers_same_authorized_view_without_side_effects`
  compara la proyección antes y después de borrar el índice, comprueba bytes
  de tareas y refs Git idénticos y ejercita también el endpoint HTTP de
  reconstrucción.
- AC5: `ac5_navigation_distinguishes_planning_repository_code_repositories_and_views`
  y la prueba pura de navegación; los intentos de editar vistas o repositorios
  de código no escriben nada.
- AC6: `ac6_response_preserves_per_source_revision_kinds_and_no_atomic_snapshot`
  y las pruebas puras de revisiones/conflicto; la respuesta conserva revisión
  o generación por fuente, `atomicSnapshot: false`, `fileRevision` por
  elemento y referencias externas opacas; AC3 cubre la revalidación de
  precondiciones antes del efecto.
- Autorización de rutas: `federation_routes_enforce_path_authorization_and_fail_closed`
  (HTTP, 401/403/404 sin efecto) y
  `authz::tests::scope_target_maps_federation_routes_to_project_and_source_actions`
  (resolución de acciones por ruta).

## Límites

- Federación de solo lectura en un sentido; no hay sincronización
  bidireccional ni atomicidad entre repositorios.
- No se usa un servicio global de grafo ni se accede a Dgraph: las
  referencias externas son valores opacos con producto propietario y
  contrato.
- El índice derivado es en memoria y desechable; reconstruirlo relee fuentes
  canónicas y registro, sin escribir tareas, mover refs ni lanzar agentes o
  pipelines.
- Cuando una fuente no es legible por autorización, su identidad y contenido
  quedan redactados; la cobertura declara la parcialidad de forma anónima.
