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

**Bootstrap + HST-01 + corte local PAR-02 (2026-12-16).** El workspace Cargo
compila y el binario responde `--help`/`--version` con su identidad de build.
Se añaden la frontera alojada de identidad verificada y registro de tenants,
proyectos y fuentes (HST-01) y la superficie local no interactiva de `init`,
`config` y lectura de tareas `task list`/`task view` en texto y JSON
(PAR-02). No hay todavía escrituras de tarea ni protocolos completos de
API/MCP/TUI (pertenecen a PAR-03, PAR-12, PAR-13 y siguientes): el programa
de trabajo es el backlog `HDB-*`. No afirmes compatibilidad por la sola
presencia de los crates.

## Identidad de build

`build.rs` embebe en la compilación la revisión corta de Git (12
caracteres hexadecimales de `HEAD`), el estado del árbol y el perfil de
Cargo:

```text
$ hodei-boards --version
hodei-boards 0.1.0 (revision <sha-corto-12>[-dirty], profile release)
```

- Si el árbol tiene cambios sin commitear (`git status --porcelain` no
  vacío), la revisión lleva el sufijo `-dirty`. Si la consulta de estado
  falla se marca `-dirty`; nunca se afirma un árbol limpio sin comprobarlo.
- Si el árbol no tiene metadatos Git utilizables o `git` no está
  disponible en tiempo de build, la revisión se reporta como `unknown`;
  nunca se inventa un valor.
- El perfil es el que Cargo usó (`debug` o `release`).
- `--help` imprime la misma línea de identidad como primera línea.
- Para que el binario entregado declare la revisión exacta del commit,
  compila desde el árbol limpio ya commiteado; `build.rs` recompila cuando
  cambia `HEAD`, la referencia de la rama, `packed-refs` o el índice.
- La lógica de formato y el fallback sin Git viven en
  `crates/hodei-boards/src/build_identity.rs`, con pruebas unitarias
  propias y de contrato en `crates/hodei-boards/tests/cli.rs`.

## Contratos publicados

| Crate | Contrato publicado | Uso en el bootstrap |
| --- | --- | --- |
| `hodei-boards-backlog` | interno (`serde`, `serde_json`) | Lectura/escritura del formato compatible Backlog.md: descubrimiento de proyecto, configuración YAML con roundtrip, parser de tareas Markdown y renderizado de texto/JSON |
| `hodei-boards-core` | `hodei-hrn = "=0.2.1"` | `WorkItemRef` y tipos puros de registro (`Project`, `BacklogSource`, `RepositoryBinding`, `BoardView`) sobre HRN canónico sin IO ni Cedar |
| `hodei-boards-store` | `hodei-hrn = "=0.2.1"` | Puerto `RegistryStore` y adaptador en memoria con claves acotadas por cuenta |
| `hodei-boards` | `hodei-authz = "=0.1.2"`, `hodei-authz-axum = "=0.2.1"` | `authz::authorize_state`/`scope_authorize_state`, middleware Axum fail-closed, casos de uso de registro y entradas HTTP/MCP/CLI remota/trabajos |

Los contratos se consumen desde crates.io; no hay dependencias `path`
hacia repos hermanos. `hodei-boards-core` mantiene modelos y reglas puras
(sin SQL, HTTP, Git ni evaluadores); la aplicación y la autorización viven
en `hodei-boards`. No se incorporan el SDK legacy, `hodei-iam`, el kernel
ni `hodei-graph-client` de Artifacts.

## Identidad verificada y registro (HST-01)

- **Autenticación por contrato.** Las entradas alojadas consumen el puerto
  publicado `PrincipalAuthenticator` y su verificación `verify_principal`:
  producen un `VerifiedContext` del que se deriva el tenant. Un header
  (`x-tenant-id`, `x-account`), un assignee, un claim o una bandera/hint del
  cliente (`--account`, cuenta pedida en una llamada MCP o en un payload de
  trabajo) nunca cambia la pertenencia.
- **Frontera entre cuentas explícita.** Los casos de uso comparan el
  `account` del HRN del recurso con la cuenta del principal verificado y
  deniegan la discrepancia con el mismo `ScopeError::NotFound` que un recurso
  ausente; la respuesta HTTP no revela existencia (404 uniforme; el middleware
  `hodei-authz-axum` devuelve 403 fail-closed y su opción
  `allow_cross_account` está desactivada por defecto). No se delega esta
  comprobación en construir `AuthorizationRequest`.
- **Registro.** Un `Project` (HRN `boards/Project`) vincula una única fuente
  propietaria de tareas (`BacklogSource`, HRN `boards/BacklogSource`) y cero
  o más repositorios de código (`RepositoryBinding`, HRN `boards/Repository`);
  enlazar repositorios no crea fuentes ni duplica tareas. La fuente conserva
  `sourceId` estable, ubicación canónica, modo de autoridad
  (`Owner`/`Federated`) y capacidades disponibles. Un `BoardView` (HRN
  `boards/BoardView`) es una vista de solo lectura en otra colección:
  registrar una vista no la convierte en fuente editable.
- **Auditoría.** Cada caso de uso registra actor (subject verificado), tenant
  (cuenta verificada), fuente referenciada y resultado mediante el puerto
  `AuditSink`.
- **Interfaces alojadas.** Fronteras finas en `hodei-boards::interfaces`:
  rutas HTTP `/work-items/{account}/{*path}`, `/projects/{account}/{*path}`
  y `/sources/{account}/{*path}` con middleware Axum; entrada de llamada MCP;
  entrada de CLI remota; entrada de trabajo de fondo. Los protocolos completos
  de API/MCP/CLI pertenecen a PAR-12/PAR-13.
- **Referencias IAM.** Las referencias IAM del registro son HRN; no forman un
  directorio nuevo de credenciales ni roles globales. No se importan
  `hodei-iam`, el kernel ni `hodei-graph-client`.

## Corte local PAR-02 (2026-12-16)

El binario `hodei-boards` incorpora la primera superficie local no
interactiva, compatible con el oráculo fijado de Backlog.md:

- **Descubrimiento de proyecto.** Resuelve la raíz por `backlog/`,
  `.backlog/`, `backlog.config.yml` en la raíz, `backlogDirectory`
  configurable y `BACKLOG_CWD`; las rutas inválidas, ambiguas o proyectos
  sin metadatos devuelven el error tipado del contrato.
- **`init`.** Crea la disposición de directorios y la configuración del
  original con y sin Git (`--no-git` nunca invoca Git), admite
  `--backlog-dir`, `--config-location`, `--task-prefix`,
  `--agent-instructions` y el resto de opciones documentadas en
  `init --help`.
- **`config get|set|list`.** Conserva comentarios, claves desconocidas,
  aliases y orden del fichero al editar; aplica los defaults y migraciones del
  snapshot sin cambiar `autoCommit` ni hooks por sorpresa. `taskPrefix` es de
  solo lectura.
- **Lectura de tareas.** `task list` y `task view` (con el alias `tasks` y
  el atajo `task <id>`) leen tareas locales con fechas legacy, CRLF y
  frontmatter YAML con escalares de bloque plegados/literales (`>-`, `|`,
  `|-`) y listas en flujo o bloque, sin escribir ficheros. Ofrecen salida de
  texto y JSON versionado (`schemaVersion` 1) con los filtros y validaciones
  equivalentes al oráculo.
- **Errores y efectos.** Los errores de argumentos, opciones, configuración y
  tareas usan el mismo canal (stderr), código de salida (1) y texto que el
  oráculo; la ayuda propia usa la marca `hodei-boards` y solo enumera los
  comandos implementados.
- **Interoperabilidad.** Un proyecto creado con `hodei-boards init` lo abre el
  oráculo fijado, y las tareas y configuración del backlog del home repo se
  leen con salida idéntica en texto y JSON (verificado sobre una copia
  temporal, sin datos privados como fixtures).

Límites de este corte: no hay escrituras de tareas, checklists ni notas
(PAR-03/HDB-5); el asistente interactivo de `config` sin subcomando y la vista
en vivo `task list --watch` quedan fuera de la superficie no interactiva
(PAR-08/HDB-13); el diagnóstico de IDs duplicados pertenece a PAR-19/HDB-14.
Los escenarios reproducibles viven en `compat/scenarios/par02-*.json` y los
tests en `crates/hodei-boards/tests/local_project.rs`.

El ejemplo de despliegue de este corte vive en
[`deploy/example/`](deploy/example/README.md): fija las versiones publicadas
observadas (`hodei-hrn` 0.2.1, `hodei-authz` 0.1.2, `hodei-authz-axum`
0.2.1), usa una política Cedar con las acciones implementadas sin inventar
claims o roles y declara almacenamiento propio de Boards.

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
Además de los stages `compat` y `contracts`, añade `workspace-tests`
(`cargo test --offline --workspace`), `release-build`
(`cargo build --offline --release`) y `binary-identity` (`--version` y
`--help` del binario release). La evidencia durable de la ejecución de
bootstrap está en `compat/evidence/pipelinek/hdb-1.json`.
Los contratos puros de identidad de escenario, resultado, comparador explícito
y recibo viven en `crates/hodei-boards-core/src/compat.rs`. El piloto de
`rust-anything` y su recibo están en `compat/pilot/`; el inventario y las
salidas derivadas de `analyze`/`obligations` están en `compat/parity/`.

## Estructura

| Pieza | Responsabilidad |
| --- | --- |
| `hodei-boards-core` | Modelo de trabajo, identidad y reglas puras, sin SQL, HTTP ni Cedar |
| `hodei-boards-backlog` | Formato compatible y adaptación de Git/Markdown |
| `hodei-boards-store` | Puerto `RegistryStore` con adaptador en memoria; proyecciones y estado operacional durable |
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
