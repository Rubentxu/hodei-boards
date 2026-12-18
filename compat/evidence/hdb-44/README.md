# Recibo HDB-44 (Agent Skills A02): interoperabilidad sin cambiar autoridad

Evidencia ejecutada contra el oráculo fijado de Backlog.md
(`lab/oracle-bin/backlog-oracle-236629be`, ver `compat/oracle.lock`) y el
candidato Hodei Boards de esta rama. Los valores exactos por caso están en
`receipt.json`; este fichero resume veredictos y reproducción.

## Veredictos

| Criterio | Veredicto | Base |
|---|---|---|
| AC1. Crear, consultar, editar y cerrar con criterios preserva semántica y formato en ambos proveedores | PASS | Recorrido CLI y recorrido MCP crear→consultar→editar (marcar criterios)→cerrar con resumen final, comparando salida normalizada, vista JSON y árboles de ficheros: idénticos en ambos proveedores |
| AC2. El descubrimiento identifica proveedor y capacidades anunciadas | PASS | MCP `initialize` idéntico (protocolo `2025-06-18`, `serverInfo backlog.md 1.57.4`, mismas capacidades e instrucciones); la base de 31 herramientas del oráculo coincide entrada a entrada y el candidato anuncia 14 extensiones adicionales (45 en total, contrato `tools.json` coincidente); CLI `--version`/`--help` identifican a cada proveedor y `instructions` coincide |
| AC3. La ausencia de extensión no cambia autoridad ni bloquea operaciones compatibles | PASS | Tarea convencional sin bloque `hodei:`: el recorrido completo funciona, la exportación declara `absent` sin tocar el fichero y la autoridad sigue siendo el fichero; versión desconocida preservada y redactada; versión válida resuelta y conservada tras ediciones base |

Conteo del recibo: 56 PASS, 0 FAIL, 2 NOT_RUN (detalle en `receipt.json`).

## Reproducción

```sh
mkdir -p lab/tmp-hdb44
TMPDIR=/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/tmp-hdb44 \
CARGO_TARGET_DIR=/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/tmp-hdb44/target \
python3 compat/runner/hdb44_receipt.py
```

El runner copia el fixture `compat/fixtures/minimal-project` por proveedor
bajo `$TMPDIR` (fuera de `/tmp` y de todo repo Git), ejecuta los recorridos
CLI y MCP contra ambos binarios, las comprobaciones de descubrimiento (AC2),
el escenario sin extensión (AC3) y las suites `mcp_stdio`, `extension`,
`task_content_edit`, `task_mutations`, `decisions_questions` y `cli`, y
reescribe este recibo.

## Adoptado frente a ejecutado

- **Ejecutado fresco aquí:** los tres recorridos AC1/AC2/AC3 contra ambos
  proveedores, las cinco herramientas MCP del gap G2 y las seis suites
  citadas (verdes, incluida la puerta `cargo test --workspace`).
- **Adoptado por identidad:** la matriz HDB-43 (45/45 contrato-despacho MCP
  y CLI en PASS fresco sobre `c4e9a76`; el diff de `crates/` hasta el HEAD
  de este recibo se registra en `candidate.git`), el diferencial histórico
  HDB-17 (31 herramientas en `ae5b1f9`, cuyo conteo queda sustituido por el
  contraste fresco 31 frente a 45) y la paridad HDB-28 para superficies no
  re-recorridas aquí.

## Hallazgo corregido en esta tarea

El recorrido G2 demostró una divergencia real: tras promover una respuesta
a decisión, las vistas MCP de la tarea mostraban `Project decision
unavailable` donde el oráculo (y la vista CLI) muestran `Project decision:
decision-1`. Causa: la ruta MCP no enlazaba las decisiones validadas antes
de renderizar, a diferencia de la vista CLI. Corregido en
`crates/hodei-boards/src/mcp/tools.rs` (`render_task` enlaza con los mismos
criterios de unicidad y correspondencia) y cubierto por la nueva prueba
`questions_decisions_and_delete_tools_keep_parity` en `mcp_stdio.rs`, que
además ejerce literalmente las cinco herramientas del gap G2
(`task_ask`, `task_answer`, `task_promote_answer`, `task_delete`,
`decision_list`).

## NOT_RUN

- **Viajes visuales de navegador:** NOT_RUN. Sin binario de navegador en el
  entorno (`chromium`, `chromium-browser`, `google-chrome` y `firefox`
  ausentes en `PATH`); las funciones servidas por la API sí están cubiertas
  por los recorridos AC1/AC2. Equivale a NOT_RUN-3 de la matriz HDB-43.
- **TUI interactiva por PTY:** NOT_RUN. Sin harness PTY interactivo
  verificado en este sandbox; las rutas no interactivas en pipe están
  cubiertas por las suites frescas. Equivale a NOT_RUN-4 de HDB-43.
- Plataformas macOS/Windows: NOT_RUN heredado (NOT_RUN-5 de HDB-43), sin
  cambios de alcance en esta tarea.

## Reconciliación de gaps de la matriz HDB-43

- **G1 (recibo HDB-17 desactualizado):** cerrado a nivel de recorrido. El
  contraste fresco fija oráculo 31 frente a candidato 45 con la base
  coincidente entrada a entrada y las 14 extensiones enumeradas.
- **G2 (cinco herramientas MCP sin llamada literal):** cerrado. La suite
  Rust las invoca literalmente y el recorrido cruzado las compara contra el
  oráculo; además destapó y corrigió la divergencia de renderizado citada.
- **G4 (viajes visuales/PTY sin evidencia fresca):** permanece NOT_RUN con
  causa; no se maquilla como PASS. Requiere un entorno con navegador y PTY
  interactivo verificado.
- **G3/G5:** sin cambios (límites declarados de HDB-36 y HDB-28).
