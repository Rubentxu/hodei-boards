# Evidencia HDB-29 (AG-01): claims nativos y elegibilidad explicada

Reproducir:

```sh
python3 compat/runner/hdb29_receipt.py
```

El runner ejecuta las suites `claims` (local), `hosted_claims`
(alojada, SQLite y PostgreSQL temporal en `/tmp` con puerto efímero,
parado al terminar con 0 residuos), los tests unitarios del contrato
puro y del proveedor de fichero, las suites de regresión tocadas
(`api_local`, `workspace`, `hosted_authorization`, `mcp_stdio`,
`planning`, `contract` del store) y `cargo fmt --check`, y escribe
`receipt.json` con el veredicto por AC. Ningún caso se marca PASS sin
haberlo ejecutado el propio runner. La suite workspace completa
(`cargo test --workspace`) también quedó en verde en el HEAD de
código.

## Diseño (6 líneas)

1. Contrato puro compartido en `hodei-boards-core::claims`: titular,
   generación monótona, lease, alcance, proveedor efectivo,
   cuarentena y delegación verificable; las decisiones
   `decide_claim/renew/release/check_confirmation` son las mismas
   para ambos proveedores.
2. Proveedor compatible: `FileClaimStore` (backlog `.locks/claims/`)
   conserva los locks de fichero de `locks.rs`; claim/renew/release
   se serializan con un mutex directorio y el registro se escribe
   atómicamente.
3. Proveedor alojado: `HostedClaimService` sobre el journal HDB-22
   (`OperationStore` SQLite/PostgreSQL); la lease del journal por
   scope (`claim:<sha256(scope)>`) es la autoridad durable de
   sucesión y generación.
4. Punto de confirmación con generación: en fichero,
   `FileClaimStore::confirm_mutation` revalida titular/generación/
   lease/cuarentena/revisión observada con el mutex retenido antes
   de ejecutar la mutación (probado con `edit_task` real en disco);
   en alojado, `prepare/confirm` del journal son el punto durable
   (probado en SQLite y PostgreSQL: el token sucesor confirma, el
   antiguo recibe `StaleGeneration`).
5. Cuarentena: la cuenta de operaciones no resueltas (indeterminadas)
   bloquea toda sucesión a cualquier hora; solo una reconciliación
   explícita (`reconcile_unresolved` en fichero, `reconcile` del
   journal en alojado) la libera. Expirar la lease nunca libera.
6. Elegibilidad: una sola función `explain_eligibility` (estado,
   dependencias visibles, autorización, reserva confirmada,
   frescura, reanudación, impacto en diamante sin doble conteo)
   tras CLI (`task explain|claim|renew|release`), MCP stdio
   (`task_explain_eligibility`, `task_claim`, `task_renew`,
   `task_release`), MCP alojado y API local
   (`GET /api/tasks/{id}/eligibility`, `POST .../claim|renew|release`).

## Límites declarados

- **Journal no compuesto en mutaciones CLI locales:** `task edit`
  sin claim conserva su semántica de locks vigente y no reclama
  atomicidad de journal. La costura exacta es
  `FileClaimStore::confirm_mutation`: las mutaciones que quieran
  fencing por claim deben pasar por ese punto (probado con un
  `edit_task` real dentro de la confirmación).
- **Delegación:** el proveedor compatible no ofrece delegación
  verificable (sin canal de principal verificado) y lo declara
  (`delegationSupported: false`, error `DelegationUnsupported`
  ante un grant presentado): una referencia de contexto, un
  assignee o una sesión nunca son un grant. El proveedor alojado
  sí la verifica (ejecutor = principal verificado presentante,
  delegador distinto con autoridad propia decidida por el
  autorizador compartido, cuenta común, acción `claim` y scope
  exactos dentro del grant y su vigencia); nunca excede el grant
  ni ninguna de las dos autoridades. Las superficies alojadas
  (MCP/API) hacen claims directos con el contexto verificado de la
  llamada; la delegación se ejercita en el servicio alojado.
- **Composición de producción alojada:** el servidor binario
  alojado permanente (con `HostedClaimService` compuesto) sigue el
  patrón de HDB-22/HDB-27 y pertenece a OPS-01. Sin servicio
  compuesto, la API con puerta responde elegibilidad con
  `claimState: "unknown"` (no elegible) y claims con 503
  fail-closed, nunca con fallback al proveedor de fichero.
- **Registro alojado en memoria:** expiración y tombstones de
  release viven en un registro del proceso; la lease durable del
  journal (titular + generación) reconstruye el registro tras un
  reinicio con la lease ya expirada, y la cuarentena se recalcula
  del journal en cada lectura. Reclamar tras la propia liberación
  reanuda la generación del journal (el journal no tiene
  transición de release); el fencing entre actores y sucesores no
  se ve afectado.
- **Cambio de proveedor:** un registro vivo del otro proveedor
  bloquea la reserva (`ProviderMismatch`, probado fichero→SQL con
  el registro real en disco); tras release/expiración reconciliada
  la secuencia de generaciones continúa en el contrato puro. En
  el camino alojado la generación servida es la del journal.
- **Escritores externos:** una edición fuera del protocolo mueve
  la revisión observada y se detecta (`RevisionMoved`/
  `freshness: "stale"`); no adquiere fencing por registrar nada y
  el titular no sobrescribe sus bytes. Registrar una reserva a
  mano en el perfil local no falsifica titularidad conferida por
  `claim()` más allá de la frontera de confianza del FS local.
- **Presupuesto de claim en CLI local:** `--actor` es el principal
  local declarado explícito. `task explain` sin `--actor` no
  casa con ningún titular (`held-by-other` si hay reserva viva).
