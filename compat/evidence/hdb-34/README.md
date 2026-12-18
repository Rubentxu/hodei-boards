# Evidencia HDB-34 (AG-04): revisión y aplicación de cambios propuestos con conflictos recuperables

Reproducir:

```sh
python3 compat/runner/hdb34_receipt.py
```

El runner ejecuta los tests unitarios del contrato puro
(`hodei-boards-core proposal`), los del sidecar de propuestas
(`hodei-boards-backlog proposals`), la integración local
(`tests/task_changes.rs`: paridad preview/apply, conflicto con
original/propuesta/vigente y borrador preservado, token no transferible y
revalidado contra claim, recibos por elemento con reutilización en
reintento y reconciliación de respuesta perdida, UI con confirmación solo
por recibo y contrato batch Backlog intacto), la integración alojada
(`tests/task_changes_hosted.rs`: binding tenant/actor/scope,
revalidación de claim alojado, fail-closed sin servicio de claims,
permisos de preview y confinamiento del sidecar), la suite MCP stdio con
las nuevas tools, las regresiones tocadas (`claims`, `hosted_claims`,
`api_local`, `workspace`, `hosted_authorization`, `cli`),
`cargo build -p hodei-boards` y `cargo fmt --all -- --check`. Después
conduce el binario en proyectos temporales bajo `/tmp` con escenarios CLI
end-to-end: preview sin efectos, apply con recibo y reintento sin
duplicado, conflicto + borrador + releer + rehacer, binding y claim,
recibos por elemento de un lote mixto (confirmado/rechazado/fallido) y el
contrato batch clásico de Backlog. Escribe `receipt.json` con veredicto
por AC; ningún caso se marca PASS sin haberlo ejecutado el runner.

## Diseño (6 líneas)

1. Contrato puro compartido en `hodei-boards-core::proposal`: binding
   tenant/actor/scope, snapshot de claim fail-closed, huella y token
   `hdbprev1-<sha256>`, estados de recibo, identidad de recibo y de
   operación, observación de efecto y decisión pura de reconciliación.
2. Sidecar `FileProposalStore` en `<backlog>/.proposals/{previews,drafts,
   operations,locks}`: claves saneadas, confinamiento de symlinks,
   escritura atómica; nunca escribe el fichero canónico de tarea.
3. Pipeline compartido en `hodei-boards-backlog::mutate`:
   `preview_edit_task_with_visible_ids` valida y renderiza sin locks ni
   escritura usando un timestamp congelado; `edit_task_with_visible_ids`
   reejecuta con revisión esperada y el mismo timestamp. Preview y apply
   usan la misma validación y alcance.
4. Casos de uso en `hodei-boards/src/task_changes.rs`:
   `preview_changes`, `view_change`, `apply_change`, `preserve_draft` y
   `redo_change`; comparten CLI, MCP y API local. Antes de cada efecto se
   persiste la operación `prepared` con su candidato para reconciliar una
   respuesta perdida por identidad de operación y revisión observada.
5. Superficies: CLI `task change preview|apply|view|redo|draft`, tools
   MCP `task_change_*`, rutas locales `/api/tasks/changes/*` y UI Hodei
   `/hodei/changes/{token}` + `/hodei/changes.js` (JS externo self-hosted,
   sin `innerHTML`, confirmación solo con recibo pertinente). En alojado
   el binding usa cuenta, sujeto verificado y HRN de la fuente; claims
   precargados del `HostedClaimService`; sin servicio compuesto 503
   fail-closed; `.proposals` confinado al root.
6. Capacidad Hodei declarada de forma aditiva:
   `capability: "hodei-boards/change-proposal@1"` y
   `baselineBatchContract: "backlog.md/batch@baseline"`. El contrato
   batch original del perfil Backlog (`task edit <ids>`) no cambia.

## Cobertura por AC

- **AC1:** preview y apply ejecutan la misma validación/alcance; el
  preview no escribe ni adquiere locks/claims; apply reejecuta el mismo
  edit y escribe los bytes propuestos.
- **AC2:** un cambio externo entre preview y apply se rechaza como
  `TASK_CHANGED` sin sobrescribir; la vista muestra original, propuesta
  y vigente; el candidato se preserva en borrador (también en fallo y
  respuesta perdida) y `redo` reconstruye la propuesta contra el estado
  vigente.
- **AC3:** token ligado a tenant/actor/scope, no transferible entre
  actores/tenants (local y alojado), revalidado contra claim vigente
  (`CLAIM_CHANGED` si aparece/cambia/expira) y revisión esperada.
- **AC4:** recibos por elemento con `confirmed`/`rejected`/`failed`/
  `indeterminate`; solo `confirmed` lleva `receiptId` y
  `resultingRevision`; reintento reutiliza confirmados sin duplicar;
  respuesta perdida se reconcilia por identidad de operación antes de
  repetir; la UI solo anuncia confirmación con recibo.
- **AC5:** el contrato batch del perfil Backlog sigue vigente (`task edit`
  multi-ID); las capacidades ampliadas se identifican como Hodei
  (`hodei-boards/change-proposal@1`, `backlog.md/batch@baseline`).

## Límites declarados

- **Sin CRDT ni edición simultánea carácter a carácter:** la propuesta se
  fija contra una revisión; un cambio concurrente produce conflicto y
  obliga a releer y rehacer.
- **Un diff no concede permisos:** preview y apply exigen la misma
  autoridad de escritura sobre cada tarea; en alojado, el principal sin
  `WriteWorkItem` no obtiene preview (404) y sin servicio de claims
  compuesto las rutas responden 503 fail-closed, sin fallback al
  proveedor de fichero.
- **Sin transacción distribuida ni rollback global entre repos:** cada
  elemento tiene su recibo; los confirmados no se reproducen al
  reintentar; un elemento indeterminado no se adivina.
- **Sidecar local:** `.proposals/` vive junto al backlog y es la fuente
  de previews, borradores y operaciones; en alojado se confina al root
  canónico y un symlink escapado se rechaza sin escribir fuera. No
  sustituye a un journal externo al proyecto.
- **UI Hodei acotada:** HTML estático con JS externo self-hosted y sin
  `innerHTML`; no modifica el bundle React upstream fijado del perfil
  Backlog.
