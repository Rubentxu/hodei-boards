# Hodei Boards

Boards es el producto de Hodei que conserva la intención de trabajo:
tareas, criterios, dependencias, decisiones de aceptación y vistas, para
que personas y agentes trabajen sobre la misma información desde la UI, la
CLI o MCP. Hodei es la marca y la plataforma; Boards es este producto.

El objetivo es un port en Rust compatible con el comportamiento
comprometido de Backlog.md, integrado con los contratos reales de Hodei
(HRN, Authz): abrir una tarea, comprender qué se pide, ver qué impide
avanzar, conocer quién actúa y con qué autoridad, revisar el resultado y
continuar desde el último hecho confirmado.

## Estado

**Bootstrap (2026-12-16).** El workspace Cargo compila y el binario
responde `--help`/`--version` con su identidad de build. No hay paridad
con Backlog.md ni capacidad de producto implementada todavía: eso es el
programa de trabajo del backlog `HDB-*`. No afirmes compatibilidad por la
sola presencia de los crates.

## Identidad de build

`build.rs` embebe en la compilación la revisión corta de Git (12
caracteres hexadecimales de `HEAD`) y el perfil de Cargo:

```text
$ hodei-boards --version
hodei-boards 0.1.0 (revision <sha-corto-12>, profile release)
```

- Si el árbol no tiene metadatos Git utilizables o `git` no está
  disponible en tiempo de build, la revisión se reporta como `unknown`;
  nunca se inventa un valor.
- El perfil es el que Cargo usó (`debug` o `release`).
- `--help` imprime la misma línea de identidad como primera línea.
- Para que el binario entregado declare la revisión exacta del commit,
  compila desde el árbol limpio ya commiteado; `build.rs` recompila cuando
  cambia `HEAD` o la referencia de la rama.

## Contratos publicados

| Crate | Contrato publicado | Uso en el bootstrap |
| --- | --- | --- |
| `hodei-boards-core` | `hodei-hrn = "=0.2.1"` | `WorkItemRef`: HRN canónico `boards/WorkItem` sin IO ni Cedar |
| `hodei-boards` | `hodei-authz = "=0.1.2"`, `hodei-authz-axum = "=0.2.1"` | `authz::authorize_state` y `WorkItemTarget`: composición Axum + política Cedar para `/work-items/{account}/{*path}` |

Los contratos se consumen desde crates.io; no hay dependencias `path`
hacia repos hermanos. `hodei-boards-core` mantiene modelos y reglas puras
(sin SQL, HTTP, Git ni evaluadores); la aplicación y la autorización viven
en `hodei-boards`. No se incorporan el SDK legacy ni el kernel de
Artifacts.

## Herramienta de porting (rust-anything)

`compat/locks/rust-anything.lock` fija la identidad observada de
`erkamyaman/rust-anything` (commit, versión, esquemas del CLI y digest
reproducible del árbol). La herramienta vive en un checkout de laboratorio
separado (`lab/rust-anything` en la raíz del workspace), no se instala
globalmente, no es dependencia runtime del producto y su MSRV declarada
(Rust 1.97) no se impone al workspace de Boards.

## Compatibilidad y oráculo

`compat/` fija el snapshot de Backlog.md que define el comportamiento de
referencia y conserva la evidencia ejecutable de la paridad. La identidad
completa del oráculo (commit `236629be15381f6c3694026854d6e53441b2280c`,
digest del árbol, runtime Bun/Node, SO, perfil de configuración y SHA-256 del
ejecutable realmente usado) está en `compat/oracle.lock`; no se identifica por
la versión npm `1.57.4` a secas. El detalle de artefactos, inventario de
superficies, normalizaciones revisadas y límites honestos está en
[`compat/README.md`](compat/README.md).

```bash
python3 compat/runner/run_compat.py oracle-selfcheck
python3 compat/runner/run_compat.py self-test
cargo test --offline -p hodei-boards-core compat
```

`pipeline.kts` ejecuta esa validación local desde PipelineK con los fixtures
versionados en `compat/fixtures/`, sin GitHub Actions ni descargas implícitas.
Los contratos puros de identidad de escenario, resultado, comparador explícito
y recibo viven en `crates/hodei-boards-core/src/compat.rs`. El piloto de
`rust-anything` y su recibo están en `compat/pilot/`; el inventario y las
salidas derivadas de `analyze`/`obligations` están en `compat/parity/`.

## Estructura

| Pieza | Responsabilidad |
| --- | --- |
| `hodei-boards-core` | Modelo de trabajo, identidad y reglas puras, sin SQL, HTTP ni Cedar |
| `hodei-boards-backlog` | Formato compatible y adaptación de Git/Markdown |
| `hodei-boards-store` | Proyecciones y estado operacional durable |
| `hodei-boards` | Composición, casos de uso, CLI/MCP/HTTP y conectores |

Cada repo conserva su propio historial y su propio `Cargo.toml`.

## Compilación y pruebas

```bash
cargo build --release
cargo test --workspace
$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/hodei-boards --help
$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/hodei-boards --version
```

El directorio de salida puede depender de la configuración de Cargo (por
ejemplo un `target-dir` compartido); `cargo metadata` reporta el real.

## Planificación

El backlog único vive en el home repo
[`Rubentxu/hodei-boards-home`](https://github.com/Rubentxu/hodei-boards-home)
(identificadores `HDB-*`), gestionado con la CLI `backlog` desde ese
directorio. Este repo no contiene tracking paralelo: sin ROADMAP operativo
ni listas de tareas propias. La propuesta de producto importada al backlog
procede del paquete `hodei-boards-propuesta-final-2026-12-16.zip`
(conservado en la raíz del workspace como procedencia).

## Licencia

MIT — véase [`LICENSE`](LICENSE). El upstream Backlog.md también es MIT;
sus avisos se conservan con cualquier código que se porte.
