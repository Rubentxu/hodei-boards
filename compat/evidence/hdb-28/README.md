# Evidencia HDB-28 (PAR-20): distribución y cierre de paridad del snapshot

Esta carpeta cierra la distribución del port del snapshot fijado
(`236629be15381f6c3694026854d6e53441b2280c`, `backlog.md` 1.57.4) y
reconcilia el denominador completo del inventario PAR-01 contra el
candidato exacto. **Veredicto global: ENTREGA PARCIAL ETIQUETADA.**
El binario es instalable y ejercitado en Linux. Tras la continuación
`hdb-28/fix` (ver abajo) la matriz no conserva ningún FAIL ni NOT_RUN
de superficies en Linux: quedan 2 desviaciones deliberadas (más macOS
y Windows sin evidencia), así que **no** se declara paridad completa
del snapshot comprometido.

## Artefactos

| Fichero | Contenido |
| --- | --- |
| `manifest.json` | Manifiesto de compatibilidad versionado (AC2): upstream, candidato y digest, dependencias, assets, React transitorio declarado, denominadores separados |
| `matrix.json` | Matriz reconciliada fila a fila (AC3/AC4): 292 superficies + 46 behaviors, con veredicto, evidencia y limitaciones por fila |
| `build_matrix.py` | Generador reproducible de `matrix.json` y `manifest.json` |
| `install-exercise.json` | Ejercicio del binario **instalado** en prefijo limpio (AC1) |
| `run_install_exercise.py` | Runner del ejercicio de instalación |
| `independence.json` | Prueba RA2-01 con Bun/Node ausentes del PATH (AC7) |
| `run_independence.py` | Runner de independencia (solo candidato; el oráculo no se ejecuta) |
| `pipelinek-run.log` | Recibo durable de PipelineK local (AC6); sin GitHub Actions |
| `rerun-create-view-edit/` | Diferencial create-view-edit reejecutado en este HEAD (PASS) |
| `rerun-hdb24-differential.json` | Diferencial HTTP PAR-21 reejecutado: 36/37, mismo único diff conocido |
| `rerun-hdb24-differential-fix.json` | Diferencial HTTP PAR-21 tras la corrección de texto (`61c88eb`): 37/37 |
| `workspace-mcp-probe.json` | Sonda MCP workspace de la continuación: 13/13 tools ejercitadas contra el oráculo |
| `run_workspace_mcp_probe.py` | Runner versionado de la sonda anterior (stdio, patrón HDB-23) |
| `rust-anything-probes.json` | Sondas de alcance rust-anything @c77173a8 (AC8) |
| `run_rust_anything_probes.py` | Runner de sondas rust-anything |

## Candidato y distribución

- Código candidato: `ba72091b0d8b5d4a2f92b77f8ae9df101951b937`
  (`feat(hdb-28): anade completions de shell e instalacion acotada` sobre
  `bfd6978`). Los commits de evidencia de esta carpeta no tocan `crates/`.
- Binario release offline:
  `CARGO_TARGET_DIR=lab/targets/hdb-28 cargo build --offline --release`,
  SHA-256 `85d8f414f1955c59805d4614b1427c56904e0244b33a518812500a554a52e131`,
  identidad `hodei-boards 0.1.0 (revision ba72091b0d8b, profile release)`
  (limpia, sin `-dirty`: se construyó con el árbol limpio).
- Instalación real verificada en prefijo temporal fuera del repo
  (`/tmp/hdb28-install`) con el instalador versionado
  `packaging/install.sh`: `bin/hodei-boards` más las completions de
  bash/zsh/fish/PowerShell bajo `share/`. El cliente web va embebido en
  el binario (sin ficheros de assets junto al ejecutable).
- Plataformas: **Linux x86_64 ejercitado** (esta evidencia); **macOS y
  Windows quedan NOT_RUN** con la evidencia ausente nombrada en la
  matriz (sin host disponible; el script PowerShell está versionado
  pero no ejercitado en Windows). Ningún PASS implícito por plataforma.

## Defecto de distribución corregido en esta tarea

El oráculo declara el comando `completion` (nodos `CLI-completion`,
`CLI-completion-__complete`, `CLI-completion-install`, formato
`FORMAT-shell-completions`, dueño PAR-20) y el candidato no lo tenía:
era un FAIL de distribución. Se implementó acotado y versionado:

- Scripts de shell en `crates/hodei-boards/assets/completions/`
  (bash, zsh, fish, pwsh) que delegan en
  `hodei-boards completion __complete <line> <point>` (mismo protocolo
  que el snapshot, con el nombre `hodei-boards`).
- `hodei-boards completion install [--shell <shell>]` escribe el script
  en la ruta de usuario de cada shell (detección por `$SHELL`, error
  explícito sin shell detectable o con shell no soportado; perfil
  PowerShell resuelto vía `pwsh` como en el snapshot).
- `__complete` cubre la estructura de comandos/subcomandos del
  inventario (incluido el anidamiento workspace y los alias
  `tasks`/`milestones`/…) y un conjunto acotado de flags. **Limitación
  declarada:** no ofrece valores dinámicos de proyecto (IDs, estados,
  rutas); donde harían falta datos del proyecto no adivina candidatos.
- Tests de contrato en `crates/hodei-boards/tests/completions.rs`
  (7 casos) y línea en `--help`.

No se encontró otro defecto de distribución: `--version`/`--help`
muestran la identidad de build (con `-dirty` solo cuando el árbol lo
está, semántica preexistente probada), los alias `tasks` y `milestones`
funcionan desde el instalado, y el servidor sirve los assets embebidos
por loopback sin red externa (el `index.html` no referencia orígenes
externos; las fuentes Geist viajan como `data:` URI en el CSS).

## Matriz reconciliada (denominador completo)

Denominador tomado de `compat/parity/surfaces.json` + `behaviors.json`:
**292 superficies** (86 CLI, 91 HTTP, 44 MCP tools, 5 MCP resources,
9 eventos, 7 TUI, 12 páginas UI, 7 flujos UI, 10 formatos, 21 flujos)
y **46 behaviors** semilla enlazados por propietario. Los 46 seeds no
sustituyen el inventario.

Resultados (ver `matrix.json` para la fila a fila):

| Vista | PASS | FAIL | DESVIACION_DELIBERADA | NOT_RUN | STALE/BLOCKED |
| --- | --- | --- | --- | --- | --- |
| Superficies (292) | 290 | 0 | 2 | 0 | 0 |
| Behaviors (46) | 46 | 0 | 0 | 0 | 0 |
| Implementado en Rust (271) | 269 | 0 | 2 | 0 | 0 |
| Con cliente React transitorio (21) | 21 | 0 | 0 | 0 | 0 |

Método de vigencia: cada fila hereda el veredicto de su recibo HDB
(`PAR-* → HDB-*` según `behaviors.json`) y la matriz registra cuántos
ficheros de `crates/` cambiaron desde el head de cada recibo. Como
todos los recibos anteriores a HDB-27 preceden cambios posteriores, en
HDB-28 se reejecutaron las suites del workspace completas vía PipelineK
(contratos + workspace-tests en verde en el candidato exacto) y, para
las superficies tocadas por los cortes recientes (caché de lectura
HDB-21 en `task.rs`, puerta alojada HDB-27 en la API local), los
diferenciales acotados: create-view-edit (PASS) y el diferencial HTTP
de HDB-24 (36/37 con el mismo único diff; 37/37 tras la corrección de
texto de la continuación). El recibo HDB-27 está
vigente sin cambios en `crates/` desde su head (`215e4e8..bfd6978`)
y su suite (`hosted_authorization`) corre dentro de workspace-tests.
Las limitaciones declaradas de cada recibo de origen siguen visibles
en los ficheros citados por fila; ninguna se convierte en PASS oculto.

Pendiente explícito (no suma a igualdad):

- **DESVIACION_DELIBERADA** `CLI-cleanup`: el oráculo confirma por
  terminal interactiva; el candidato selecciona por banderas
  `--age/--yes/--dry-run` y sin confirmación no archiva nada.
- **DESVIACION_DELIBERADA** `CLI-doctor`: ante UTF-8 inválido el
  oráculo sustituye y cuenta sano; el candidato detecta, no escribe y
  reporta (HDB-14).
- **NOT_RUN** paquetes macOS/Windows (arriba).

## Continuación `hdb-28/fix` (correcciones acotadas)

Candidato de código de esta continuación: `61c88eb` sobre `b751088`
(binario release SHA-256 `1ab21d75…`, identidad
`hodei-boards 0.1.0 (revision 61c88ebb61f8, profile release)`).
Denominador intacto: 292 superficies + 46 behaviors.

### FAIL de texto en `POST /api/tasks/duplicates` (corregido)

Con el cuerpo vacío el oráculo devuelve `Unexpected end of JSON
input`: en el snapshot (`src/server/project.ts`,
`handleRepairDuplicateTasks`) el cuerpo se lee con
`await req.json()` y cualquier error de parseo cae en el `catch`
general, que responde 400 con el mensaje del parser de Bun. El
candidato colapsaba ese caso en la frase de contrato, que sí es la
respuesta del oráculo cuando el cuerpo es JSON válido pero sin
`fingerprint` utilizable. La corrección (`61c88eb`) solo cambia el
texto en el perfil local sin puerta y con cuerpo vacío (solo
espacios): mismo 400, mismos efectos y misma frase para el JSON sin
fingerprint. La ruta hermana `POST /api/tasks/cleanup/execute` no
comparte el patrón: el oráculo captura el parseo
(`req.json().catch(() => null)`) y responde su frase de contrato, que
el candidato ya igualaba (pasos `execute_*` del diferencial en PASS
antes y después). Con puerta alojada el texto no cambia y no se
reabre ninguna filtración: el mensaje es local y previo a cualquier
dato de proyecto.

Reejecución: `python3 compat/runner/hdb24_differential.py` contra el
binario de este HEAD → 37/37 (`rerun-hdb24-differential-fix.json`);
el paso `duplicates_post_no_body` pasa de `bodyMatch:false` a
`match:true` con ambos textos `Unexpected end of JSON input`.

### Las 13 tools MCP de workspace (ejercitadas)

Transporte real: MCP por **stdio** (`mcp start` con cwd en la raíz
de un workspace multiproyecto con `backlog-workspace.yml`), el mismo
patrón del runner de HDB-23; en ese modo el servidor expone el
ámbito workspace (13 tools) en vez de las 31 standalone. El oráculo
fijado sí expone este ámbito (fuente `src/mcp/tools/workspace/` y
`documents`/`decisions` con prefijo `workspace_`), así que la
comparación es diferencial contra el oráculo, no solo contra el
contrato de HDB-23.

La sonda `run_workspace_mcp_probe.py` construye en `/tmp` dos
workspaces idénticos (alpha/beta/gone), ejecuta una llamada real por
tool (las de creación alimentan a view/update/list/promote de la
misma corrida) y compara los resultados normalizando rutas raíz y
timestamps, además del listado final de ficheros. Resultado:
**13/13 PASS** con efectos idénticos (`workspace-mcp-probe.json`):
`workspace_list_projects`, `workspace_project_tools`,
`workspace_project_call` (incluido el error al proyecto `gone`),
`workspace_decision_promote` (origen retirado en ambos),
`get_backlog_instructions` (ámbito workspace), `workspace_document_*`
(create/list/view/update) y `workspace_decision_*`
(create/list/view/update). `workspace_document_view`,
`workspace_document_update` y `workspace_decision_update` no los
cubría el recibo de HDB-23; quedan cubiertos por esta sonda contra
el oráculo.

## Independencia (AC7/RA2-01) y denominadores

`independence.json` ejecuta un subconjunto declarado del corpus
(`--version`, create/list/view, search, `__complete`, MCP
initialize+tools/list y el índice web) **solo con el candidato** y con
`PATH` restringido a `<prefijo>/bin:/usr/bin:/bin`, sin `bun` ni `node`
(assertado en el propio reporte; el oráculo no se ejecuta). Resultado:
fallback cero verificado en lo ejercitado. En el código del producto
no hay bridges ni front-door en runtime (las únicas invocaciones a
`node` viven en tests de interoperabilidad de locks, fuera del camino
del binario). El cliente React permanece declarado aparte: es el
bundle original embebido y servido por el propio binario, no un
fallback del backend.

Denominadores publicados por separado en el manifiesto: **269/271**
superficies implementadas en Rust en PASS (backend/CLI/TUI/MCP/HTTP/
eventos/formatos/flujos no-web) frente a **21/21** con el cliente React
transitorio. Ningún total con cliente heredado se presenta como
portado a Rust, y el manifiesto no afirma «100% Rust» ni aceleración:
la evidencia PERF es la de HDB-21 y se cita sin re-medir.

## PipelineK (AC6)

`pipelinek run` sobre `pipeline.kts` (sin GitHub Actions): las 5
etapas en SUCCESS (`compat`, `contracts`, `workspace-tests`,
`release-build`, `binary-identity`), 123,12 s medidos con
`/usr/bin/time` (presupuesto de integración 300 s; el primer build
release en frío va aparte). El recibo durable es `pipelinek-run.log`.
Nota honesta: la etapa `compat` reescribe `compat/evidence/latest/`
(marcas temporales), así que la identidad que imprime la etapa
`binary-identity` lleva sufijo `-dirty`; restaurados esos ficheros,
el binario instalado desde árbol limpio reporta la revisión limpia
`ba72091b0d8b` (verificado con `--version`). La base durable del run
quedó en `/tmp/hdb28-pipelinek/` (fuera del repo, transitoria).

## rust-anything (AC8/RA2-02)

Herramienta fijada `c77173a8…` (binario reconstruido con el mismo
SHA-256 que registra el índice derivado de PAR-01). El candidato ya
es un binario Rust independiente no creado con su scaffold, así que:

- `app lift`: **no aplica** (nada que retirar: fallback cero ya
  demostrado); no se exige ni se ejecuta lift.
- `gate`: **no aplica** (comprueba crates de `bridge`; el candidato no
  tiene ninguno). Sin waivers, bindings ni tolerancias.
- `app drift`: **NOT_RUN** (no hay grabación `rust/app-cases/` del
  candidato contra la que derivar; el baseline derivado de PAR-01 no
  se mueve).
- `obligations`/`analyze` de PAR-01: **citados** desde
  `compat/parity/derived/` sin regenerar.

Detalle y salidas: `rust-anything-probes.json`.

## Veredicto por criterio de aceptación

| AC | Veredicto | Base |
| --- | --- | --- |
| AC1 paquetes/instalación | PASS en Linux; NOT_RUN macOS/Windows | `install-exercise.json` (14/14) desde el prefijo limpio |
| AC2 manifiesto | PASS | `manifest.json` (sin «100% Rust» ni aceleración no medida) |
| AC3 denominador completo | PASS | 292 superficies + 46 behaviors publicados |
| AC4 sin ocultos | PASS (reconciliado) | Tras la continuación: 0 FAIL + 2 desviaciones declaradas fila a fila; las 13 MCP de workspace ejercitadas |
| AC5 parcial etiquetado | PASS (etiqueta aplicada) | Entrega parcial explícita; no se cierra como paridad completa |
| AC6 PipelineK | PASS | `pipelinek-run.log`, SUCCESS en 123,12 s |
| AC7 independencia RA2-01 | PASS (subconjunto declarado) | `independence.json`, fallback cero sin Bun/Node en PATH |
| AC8 rust-anything RA2-02 | PASS con alcance declarado | `rust-anything-probes.json`; drift NOT_RUN sin grabación del candidato |

## Reproducción

```sh
export CARGO_TARGET_DIR=/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/targets/hdb-28
cargo build --offline --release
sh packaging/install.sh "$CARGO_TARGET_DIR/release/hodei-boards" /tmp/hdb28-install
python3 compat/evidence/hdb-28/run_install_exercise.py --prefix /tmp/hdb28-install --repo-root .
python3 compat/evidence/hdb-28/run_independence.py --prefix /tmp/hdb28-install --repo-root .
python3 compat/evidence/hdb-28/run_rust_anything_probes.py --repo-root .
python3 compat/evidence/hdb-28/build_matrix.py --repo-root . --candidate-bin /tmp/hdb28-install/bin/hodei-boards
pipelinek validate --compile-only pipeline.kts
pipelinek run --db /tmp/hdb28-pipelinek/pipeline.db --control-root /tmp/hdb28-pipelinek/control pipeline.kts
```

Continuación `hdb-28/fix` (candidato `61c88eb`):

```sh
export CARGO_TARGET_DIR=/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/targets/hdb-28-fix
cargo build --offline --release
python3 compat/runner/hdb24_differential.py \
  --oracle-bin /var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/oracle-bin/backlog-oracle-236629be \
  --candidate-bin "$CARGO_TARGET_DIR/release/hodei-boards" \
  --out compat/evidence/hdb-28/rerun-hdb24-differential-fix.json
python3 compat/evidence/hdb-28/run_workspace_mcp_probe.py \
  --oracle-bin /var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/oracle-bin/backlog-oracle-236629be \
  --candidate-bin "$CARGO_TARGET_DIR/release/hodei-boards" \
  --out compat/evidence/hdb-28/workspace-mcp-probe.json
python3 compat/evidence/hdb-28/build_matrix.py --repo-root . \
  --candidate-bin "$CARGO_TARGET_DIR/release/hodei-boards" --candidate-ref 61c88eb
```
