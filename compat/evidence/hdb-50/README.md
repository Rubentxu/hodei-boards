# Recibo HDB-50 (Agent Skills A09): descubrimiento progresivo en Agent Skills

Evidencia de composición a nivel de skill/proveedor, ejecutada fresca contra
el oráculo fijado de Backlog.md (`lab/oracle-bin/backlog-oracle-236629be`,
ver `compat/oracle.lock`) y el candidato Hodei Boards de esta rama. Los
valores exactos por caso están en `receipt.json`; este fichero resume
veredictos y reproducción.

## Veredictos

| Criterio | Veredicto | Base |
|---|---|---|
| AC1. Backlog.md convencional sigue funcionando | PASS | Entorno solo-oráculo: `tools/list` anuncia 31 herramientas y 0 extensiones; el recorrido crear→consultar→editar→cerrar completa en baseline, sin bloque `hodei:` y sin invocar ninguna extensión. Con el candidato, una tarea convencional sin bloque completa igual y la exportación declara `absent`/`ambiguous` sin tocar el fichero |
| AC2. Boards usa extensiones solo si anunciadas | PASS | El candidato anuncia 45 (= 31 entradas idénticas a las del oráculo + 14 extensiones); el cliente progresivo usa `task_explain_eligibility` y `task_evidence_list` por estar anunciadas, con todo lo enviado ⊆ lo anunciado. Negativo: frente a la respuesta de 31 del oráculo, `task_claim` se rechaza en local sin enviarse, y una sonda cruda separada confirma que el oráculo lo rechaza (`-32602: Tool not found`) |
| AC3. No se introduce skill nueva ni fase obligatoria | PASS por construcción | El diff verificado por el runner no contiene ningún `SKILL.md` ni cambios en código fuente del producto: solo el test de composición, el runner, esta evidencia y el texto de referencia consultable (`provider-discovery-reference.md`), que no impone pasos |
| AC4. Escenarios de ausencia y capacidad parcial pasan | PASS | Ausencia: exportación `absent` de solo lectura y proyecto vacío en ambos proveedores (`tools/list` vacío + `backlog://init-required`, cero invocaciones, directorio intacto). Parcial: versión de extensión desconocida preservada y redactada sin interpretar su ACL/claims y con el fichero intacto; bloque válido que se resuelve y sobrevive a ediciones baseline; subconjunto anunciado simulado que degrada en local a la vista baseline sin tocar el fichero |

Conteo del recibo: 17 PASS, 0 FAIL, 3 NOT_RUN (detalle en `receipt.json`).
Tests de composición versionados: `crates/hodei-boards/tests/progressive_discovery.rs`
(4 tests, cliente progresivo sobre el servidor MCP real).

## Reproducción

```sh
mkdir -p lab/tmp-hdb50
TMPDIR=/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/tmp-hdb50 \
CARGO_TARGET_DIR=/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/tmp-hdb50/target \
python3 compat/runner/hdb50_receipt.py
```

El runner trabaja en copias del fixture bajo `$TMPDIR` (fuera de `/tmp` y
de todo repo Git), ejercita ambos binarios con un cliente que descubre
`tools/list` antes de invocar, ejecuta las suites `progressive_discovery`,
`mcp_stdio` y `extension`, enumera el diff para AC3 y reescribe
`receipt.json`.

## Fresco frente a adoptado

- **Ejecutado fresco aquí:** los cuatro escenarios de composición (i)–(iv),
  el negativo de extensión no anunciada (rechazo en local y sonda cruda),
  la versión desconocida y la válida, el proyecto vacío en ambos
  proveedores, las tres suites citadas y, fuera del runner,
  `cargo test --offline --workspace` en verde (769 tests listados, salida 0)
  y el `self-test` de compatibilidad (salida 0; su reescritura de
  `compat/evidence/latest/` se revirtió, no forma parte de esta entrega).
- **No adoptado de HDB-44:** su HEAD de recibo es
  `3708c0cdc1b9b4ec1879a49189bf4efbe4f2d1a8` y `crates/` cambió desde
  entonces (31 ficheros, entre ellos `mcp/tools.rs` y `backlog/lib.rs`; ver
  `candidate.git` en `receipt.json`), así que nada de su evidencia se adopta
  por identidad: todo lo reutilizado (ausencia, versión desconocida,
  resolución válida, anuncio 31 frente a 45) se re-ejecutó fresco sobre el
  candidato actual.
- **Adoptado de la matriz HDB-43:** solo el inventario de operaciones (31
  baseline + 14 extensiones y sus equivalentes CLI); ningún veredicto se
  adopta sin un caso fresco arriba.

## NOT_RUN

- **Recorrido solo-oráculo dentro de la capa cargo:** NOT_RUN. Las suites de
  integración solo disponen del binario candidato (`CARGO_BIN_EXE_…`); el
  escenario solo-oráculo se ejecuta fresco en el runner contra el oráculo
  fijado.
- **Viajes visuales de navegador:** NOT_RUN. Sin binario de navegador en el
  entorno; las funciones servidas por la API están cubiertas por los
  recorridos anteriores.
- **TUI interactiva por PTY:** NOT_RUN. Sin harness PTY interactivo
  verificado en este sandbox; las rutas no interactivas están cubiertas por
  las suites frescas.

## Texto de referencia entregado

`provider-discovery-reference.md` (este directorio): texto breve y exacto,
en español, listo para incorporar tal cual a las referencias de
`backlog-agile-workflow`/`delegated-task-loop`. Describe el descubrimiento
(`initialize` no distingue al proveedor; `tools/list`, `--version` y la
exportación por tarea sí), la regla «extensión solo si anunciada», el
fallback convencional, la degradación parcial o por ausencia sin cambio de
autoridad y las capacidades extendidas reales hoy (claims, cápsulas,
evidencia, ejecución y dossier como opcionales). No crea ninguna skill ni
ninguna fase obligatoria: las skills estándar viven en el ámbito de usuario
y no se versionan en este workspace; aplicar el texto a sus referencias
queda del lado del supervisor/persona.
