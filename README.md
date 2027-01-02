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

**Bootstrap + HST-01 + cortes locales PAR-02, PAR-03, PAR-04, PAR-10, EXT-01, PAR-05, PAR-11, PAR-06, PAR-08, PAR-09, PAR-07, PAR-12, PAR-13 y PAR-14 (2026-12-17).** El
workspace Cargo compila y el binario responde `--help`/`--version` con su
identidad de build. Se añaden la frontera alojada de identidad verificada y
registro de tenants, proyectos y fuentes (HST-01), la superficie local no
interactiva de `init`, `config` y lectura de tareas `task list`/`task view`
en texto y JSON (PAR-02), la escritura preservadora `task create`/`task edit`
con locks interproceso, resolución fail-closed de IDs y revisión SHA-256
opcional (PAR-03), la edición PAR-04 de criterios indexados, secciones de
ejecución, comentarios y lotes mixtos con paridad de oráculo, la gestión
documental Markdown `doc create|update|view|list|archive|restore|delete` con
selectores managed/file, rutas relativas validadas, locks por identidad
estable y puerto de records con raíz explícita (PAR-10), y el ciclo de vida
`task archive|restore|delete|demote` y `draft list|create|view|edit|archive|promote`
con enlaces consistentes, limpieza de referencias y reserva de IDs vía puerto
Git (PAR-05), las decisiones de proyecto y preguntas de tareas
`decision create|edit|view|list|archive|restore|delete` y
`task ask|answer|promote-answer` con `needsFeedback` y promoción idempotente
(PAR-11), la búsqueda compartida de tareas, documentos y decisiones
`search [query]` con ranking de Fuse, score visible y filtros por estado,
tipo, proyecto, prioridad y fichero modificado (PAR-09), la planificación PAR-06 con readiness de dependencias sobre el
corpus completo, grafo en texto y JSON, subtareas, orden ordinal/prioridad/ID,
ventanas de lista, configuración no inglesa y ciclo de vida de hitos en
ficheros con due-date y tratamiento clear/keep/reassign de tareas (PAR-06), la
lectura de ramas y las vistas en vivo con cancelación correcta y señales
130/143 (PAR-08), y la escritura con Git que acota el commit a las rutas de la
operación, comparte IDs entre worktrees y ejecuta callbacks solo en el perfil
local confiable (PAR-07). La API local REST con su WebSocket de eventos y el
bundle del cliente original fijado se sirven por `hodei-boards browser`
(PAR-13), y el servidor MCP stdio de proyecto y las instrucciones de agentes
por `hodei-boards mcp start`, `hodei-boards instructions` y
`hodei-boards agents` (PAR-12). La interfaz de proyecto del cliente heredado se sirve conectada a la API
local Rust (PAR-14). Desde ese corte llegaron las superficies de terminal
que `--help` enumera hoy (`board`, `overview`, `workspace browse/list`,
`portfolio` y `cleanup`, entre otras): el párrafo anterior describe el
corte de 2026-12-17, no el estado vigente, que es el de la sección
«Estado revisado» siguiente. El programa de trabajo sigue en el backlog
`HDB-*`. No afirmes compatibilidad por la sola presencia de los crates.

### Estado revisado (2027-01-02)

Revisado contra el binario `0.1.0` de la revisión `6907080c970f`
(`--help`, `--version` y `capabilities discover --json` coinciden en
revisión; el catálogo servido declara 67 capacidades en perfil
`local`). Lo vigente hoy:

- **Superficies de terminal.** Existen las TUIs `board` (tablero
  Kanban; sobre pipe imprime Markdown), `overview` (estadísticas;
  sobre pipe imprime texto plano) y `workspace browse` (exige terminal
  interactiva), además de `workspace list`, `portfolio` multiproyecto
  y `cleanup`/`doctor` para mantenimiento. No toda superficie de
  terminal es una capacidad del catálogo de `capabilities discover`.
- **Apertura local y remota.** `open --no-open --port <puerto>` sirve
  el panel local mono-usuario en terminal sin lanzar navegador de
  escritorio y se para por señal o inactividad; el servicio de equipo
  es `serve-team` (TLS y autorización), un proceso distinto del panel
  local sin autenticar. Solo el perfil remoto seleccionado actúa
  (véase HDB-387 más abajo). La apertura por icono de escritorio no
  forma parte de la evidencia de esta revisión: la vía acreditada es
  la terminal.
- **Canales.** Ningún perfil es `stable` todavía: `local` y `private`
  van en `candidate` y `team` en `dev`
  ([`deploy/install-manifest.md`](deploy/install-manifest.md)). La
  descarga pública (Release y npm) sigue pendiente y sin enlaces; lo
  disponible hoy es el paquete local controlado de `packaging/`. Un
  perfil `candidate` no es una promesa de descarga pública.
- **Home de desarrollo ≠ almacenamiento del producto.** El home repo
  `hodei-boards-home` guarda steering y backlog `HDB-*`; el producto
  guarda sus datos en cada proyecto (`backlog/`, modo filesystem) o en
  los directorios por usuario (`init --personal`:
  `$XDG_DATA_HOME/hodei/boards/projects/<slug>` con su catálogo en
  `$XDG_CONFIG_HOME/hodei/boards/`), nunca en el home repo.

Las secciones «Corte local PAR-xx (2026-12-17)» describen los límites de
su fecha: si contradicen a esta sección o a `--help`, manda esta sección
y el binario. La evidencia de esta revisión vive en
[`compat/evidence/hdb-379/receipt.json`](compat/evidence/hdb-379/receipt.json),
con sus NOT_RUN explícitos (icono de escritorio, dos clientes remotos
vivos y TTY interactiva).

## Primera instalación y soporte

La página por perfil (local privado, Kubernetes privado y equipo),
con el comando de instalación real de cada uno, la primera tarea en
menos de cinco minutos y la vuelta a N−1, está en
[`docs/perfiles.md`](docs/perfiles.md). El ejemplo de cinco minutos
ejercitable es [`docs/ejemplo-cinco-minutos.md`](docs/ejemplo-cinco-minutos.md),
y la política de vuelta a la versión anterior está en
[`docs/politica-n-1.md`](docs/politica-n-1.md). Para incidencias,
adjunta la salida redactada de `hodei-boards doctor --support`
(nunca secretos ni contenido de tareas); para vulnerabilidades,
sigue [`SECURITY.md`](SECURITY.md). Los canales de descarga externa
pública (Release y npm) están pendientes de publicar: esta documentación
no enlaza a ellos hasta que existan. Lo disponible hoy es el paquete
local controlado del perfil local en canal `candidate` (`packaging/`);
ningún perfil es `stable` todavía y un `candidate` no es una promesa de
descarga pública (véase «Estado revisado» arriba).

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
| `hodei-boards-backlog` | interno (`serde`, `serde_json`, `hodei-boards-fs`) | Lectura/escritura del formato compatible Backlog.md: descubrimiento de proyecto, configuración YAML con roundtrip, parser de tareas Markdown y renderizado de texto/JSON |
| `hodei-boards-fs` | interno (sin dependencias externas) | Primitivas atómicas de fichero en Linux (`renameat2` con `RENAME_EXCHANGE` y `RENAME_NOREPLACE`) encapsuladas con API segura |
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
  de API/MCP/CLI alojados pertenecen a PAR-12 y siguientes; la API local
  REST (PAR-13) y el servidor MCP stdio de proyecto (PAR-12) tienen sus cortes
  propios.
- **Referencias IAM.** Las referencias IAM del registro son HRN; no forman un
  directorio nuevo de credenciales ni roles globales. No se importan
  `hodei-iam`, el kernel ni `hodei-graph-client`.

## Perfil alojado HST-03: autorización antes de serializar (HDB-27)

El perfil alojado comparte un único evaluador y un único orden de
filtrado en todas las superficies habilitadas (HTTP alojado de
consultas, entrada MCP alojada y la API local de compatibilidad con
puerta): el caso de uso carga el ámbito confiable (cuenta, proyecto y
fuente desde el registro y el principal verificado) y el corpus
fuera del evaluador, decide por registro con `Authorizer::decide`
síncrono y sin IO, y solo entonces serializa tareas, documentos,
decisiones, búsqueda (con snippets), conteos/facets, readiness,
exportaciones y eventos. Ninguna ruta pública de compatibilidad
evita el filtro en perfil alojado y la interfaz de usuario nunca es
la frontera: la TUI y el cliente React consumen resultados ya
filtrados por el servidor en perfil alojado.

Claves de la frontera:

- **Esquema declarado** (`boards-authz-1`): entidades `Project`,
  `BacklogSource`, `WorkItem` (tarea), `Document` y `Decision`;
  acciones de lectura/escritura de cada entidad; principales
  `Iam::User` e `Iam::ServiceAccount`. La conversión entre
  `hodei_hrn::ActionId` y `hodei_authz::ActionId` es explícita en el
  adaptador (`hosted.rs`). Los atributos de cada decisión (cuenta,
  proyecto, fuente) proceden solo del ámbito confiable cargado por
  el caso de uso: el texto de una tarea no le concede un proyecto, y
  relaciones, asignación o claims no conceden permisos.
- **Bundle efectivo:** un borrador administrativo no decide hasta
  publicarse. Publicar valida revisión, versión de esquema y
  sintaxis; el diagnóstico observable expone revisión, esquema,
  cuenta/ámbito y conteo de políticas, nunca texto de políticas.
  Las decisiones, la caché alojada y las suscripciones se ligan a la
  revisión efectiva: publicar purga la caché obsoleta y deja
  obsoletos cursores y suscripciones anteriores.
- **Cursores y eventos:** cursores opacos ligados a principal,
  cuenta y revisión; reconectar con un cursor de otra revisión no
  reproduce eventos. Las suscripciones SSE/WebSocket se revalidan
  contra la revisión vigente y se cortan al revocar.
- **Caché:** la caché en disco de HDB-21 se omite por completo en
  modo alojado (`HODEI_BOARDS_HOSTED_MODE`); la caché alojada usa
  claves cuenta+principal+fuente+revisión+consulta. Sin la variable,
  el perfil local y su evidencia PERF no cambian.
- **Exportación:** solo recursos autorizados, con cobertura parcial
  declarada mediante conteos anónimos por tipo, sin nombres de
  recursos denegados; las referencias a registros retenidos se lavan
  en lo serializado.
- **Readiness:** una dependencia no visible no cuenta como resuelta
  ni filtra su título o ID en las explicaciones alojadas.

Superficies locales sin canal de credenciales (CLI, TUI, MCP stdio,
`browser` y su exportación estática) son perfil local mono-principal:
en un proceso marcado como alojado se niegan fail-closed en vez de
servir sin filtro. El journal de HDB-22 no se usa como garantía
sobre mutaciones CLI (aún no está compuesto en esos flujos). No se
emplea RLS de PostgreSQL en este corte: no hay despliegue alojado
compuesto que lo refuerce y nunca sustituiría la autorización por
actor/acción/fuente/recurso. La matriz adversa reproducible vive en
`compat/evidence/hdb-27/` con su runner.

## Perfil alojado HST-04: federación de fuentes con revisión y cobertura (HDB-32)

La federación es una **proyección de solo lectura reconstruible** sobre las
fuentes de tareas registradas en el registro HST-01; no crea un segundo
backlog ni una autoridad paralela. Cada elemento se identifica globalmente
por la HRN de su fuente propietaria y su ID visible
(`<source-hrn>::<visible-id>`), de modo que dos fuentes con el mismo ID
visible aparecen como registros distintos y una mutación solo puede
dirigirse a su propietario editable.

- **Contratos puros** (`hodei-boards-core::federation`):
  `SourceRevision` distingue por tipo el SHA de Git (`git-sha`, con
  `gitRef`) de la generación de un proveedor externo
  (`provider-generation`, con `provider`); `GlobalWorkItemId`,
  `SourceFreshness`, `CoverageStatus`, `ProviderStatus`/`ProviderFailure`,
  `index_decision` (invalidación por revisión o digest de contenido),
  `check_owner_revision` (compare-and-swap recuperable),
  `project_navigation` y `ExternalReference` (referencias opacas por
  contrato de su producto propietario).
- **Servicio y adaptador** (`hodei-boards::federation`): el puerto
  `FederationSourceAdapter` permite fuentes Git locales o proveedores
  externos. `LocalGitSourceAdapter` resuelve la revisión Git desde la
  referencia configurada de cada fuente, lee las tareas del proyecto y
  calcula un digest de contenido para detectar cambios humanos sin commit.
  Cada consulta comprueba revisión y digest: si cambiaron, invalida el índice
  derivado y reconstruye la proyección autorizada; si no, reutiliza el índice
  en caché. El índice es derivado, en memoria y desechable: borrarlo y
  reconstruirlo recupera la misma vista autorizada y no escribe tareas ni
  mueve referencias.
- **Cobertura y errores parciales**: si un proveedor falla
  (`unavailable`), agota un límite (`limit-exhausted`) o el principal no
  puede leer la fuente (`permission-denied`), la respuesta conserva los
  resultados disponibles y declara cobertura `partial` o `unknown` (nunca
  ausencia falsa) con la revisión/generación conocida y su antigüedad por
  proveedor. Una fuente denegada por autorización se cuenta de forma anónima
  en `coverage.withheldSources` y no expone su identidad ni sus registros.
- **Mutaciones al propietario único**: solo la fuente de planificación con
  autoridad `Owner` y capacidad de escritura acepta ediciones; las fuentes
  federadas, los repositorios de código y las vistas son de solo lectura.
  Cada elemento de la proyección expone `fileRevision` (digest del fichero
  canónico) para enviarlo como `expectedFileRevision`; antes de cualquier
  efecto se revalidan la revisión esperada y el digest del fichero, y una
  referencia adelantada o un fichero cambiado devuelve un conflicto
  recuperable (409 `ref_conflict` / `stale_file_revision`) sin
  sobrescribir la edición humana. Una edición confirmada actualiza solo el
  fichero y la referencia de la fuente propietaria.
- **Navegación**: los descriptores `planning-repository`,
  `code-repository` y `board-view` son distintos; solo el repositorio de
  planificación puede ser editable, y código y vistas nunca se publican como
  copias editables.
- **Superficies consumibles** (router HTTP alojado sobre el mismo evaluador):
  `GET /projects/{account}/{project}/federation` devuelve la proyección con
  `atomicSnapshot: false`, `coverage`, `providers`, `navigation` e
  `items`; `POST /projects/{account}/{project}/federation/rebuild` borra y
  reconstruye el índice; `PATCH /sources/{account}/{source}/items/{item}`
  aplica una edición condicional al propietario. Las rutas exigen
  `ReadProject` para consultar, `WriteProject` para reconstruir y
  `WriteSource`/`WriteWorkItem` para editar; sin credenciales o con alcance
  insuficiente fallan cerradas (401/403/404) antes de cualquier efecto. Cada
  respuesta conserva la revisión o generación de cada fuente y no presenta un
  snapshot global atómico.
- **Límites declarados**: sin sincronización bidireccional entre autoridades
  múltiples, sin atomicidad de una operación entre repositorios y sin
  servicio global de grafo obligatorio; no se accede a Dgraph ni se replica
  el catálogo de otro producto. La evidencia reproducible vive en
  `compat/evidence/hdb-32/` con `compat/runner/hdb32_receipt.py`.

## Remotos, descubrimiento versionado y autoridad única por fuente (HDB-387)

El registro puro separa tres identidades que antes se confundían en
el perfil: el alias remoto es solo el nombre local del servicio de
sincronización, la réplica es la copia local autorizada vinculada a
ese servicio, y la fuente conserva su HRN canónico. Promover una
copia local a compartida exige confirmación explícita y conserva
exactamente los HRN de proyecto y fuente; mientras una réplica está
activa, activar otra distinta para la misma fuente es un conflicto,
y todo cambio de autoridad se rechaza mientras existan operaciones
con resultado indeterminado registradas. La autoridad anterior se
conserva recuperable mediante una única transición de restauración.

El servidor de equipo publica `GET /.well-known/hodei-boards` con un
documento de descubrimiento versionado (esquema, protocolo remoto,
rutas API, contrato de sincronización y transporte MCP). Sin
credenciales el documento no enumera ningún espacio privado; tras
presentar una credencial aceptada, solo nombra el espacio servido
cuando su decisión `ReadProject` lo autoriza. El cliente remoto
(`remote discover`, `remote login`, SDK) negocia ese documento antes
de presentar el token y rechaza destinos incompatibles sin sustituir
el perfil válido; un servidor anterior sin descubrimiento conserva
el login explícito por sonda (compatibilidad N−1). Reapuntar un
perfil existente a otro destino exige `--allow-origin-change`; el
perfil y la credencial sustituidos quedan recuperables con
`remote restore-previous`. Solo el perfil seleccionado actúa: dos
remotos configurados nunca habilitan doble escritura sobre una
fuente. El SDK (`fetchRemoteDiscovery`/`discover`) refleja el mismo
contrato con los mismos códigos `REMOTE_*`.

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

Límites de este corte: no había escrituras de tareas, checklists ni notas (la
creación y edición preservadora se añaden en PAR-03/HDB-5); el asistente
interactivo de `config` sin subcomando y la vista en vivo `task list --watch`
quedan fuera de la superficie no interactiva (PAR-08/HDB-13); el diagnóstico
de IDs duplicados pertenece a PAR-19/HDB-14. Los escenarios reproducibles
viven en `compat/scenarios/par02-*.json` y los tests en
`crates/hodei-boards/tests/local_project.rs`.

El ejemplo de despliegue de este corte vive en
[`deploy/example/`](deploy/example/README.md): fija las versiones publicadas
observadas (`hodei-hrn` 0.2.1, `hodei-authz` 0.1.2, `hodei-authz-axum`
0.2.1), usa una política Cedar con las acciones implementadas sin inventar
claims o roles y declara almacenamiento propio de Boards.

## Corte local PAR-03 (2026-12-16)

El binario incorpora `task create` y `task edit` sobre el oráculo fijado,
con representación de documento preservadora y mutación mínima:

- **Creación y edición preservadoras.** `task create` admite los metadatos
  upstream (estado, prioridad, tipo, proyecto, fechas, labels, milestone,
  dependencias, referencias, documentación, ficheros modificados, ordinal,
  padre, AC/DoD y secciones de plan/notas/resumen). `task edit` modifica solo
  los campos y secciones solicitados: la metadata desconocida del frontmatter
  se conserva como fuente cruda, los comentarios y el estilo de flujo se
  mantienen, las secciones ajenas del cuerpo conservan sus bytes y los finales
  de línea del fichero se preservan (incluido el BOM UTF-8 si estaba presente).
  Una edición no-op no reescribe el fichero.
- **Anclas/aliases/merges YAML fail-closed.** Antes de escribir se rechazan
  las referencias YAML preservadas que se romperían o que prevendrían aplicar
  el cambio solicitado, con el mensaje del contrato y el árbol intacto; los
  comentarios y el contenido de escalares de bloque no cuentan como anclas.
  También se rechaza fail-closed un campo propio que use ancla, alias o merge
  (para no reescribirlo con otro valor) y un merge, incluso transitivo, en
  secuencia de bloque (indentada o al mismo nivel), en secuencia de flujo
  multilínea o en mapa de flujo multilínea, que aporte una clave propia siempre
  serializada sin campo explícito. Las claves YAML entre comillas se decodifican
  con sus escapes (`"sta\u0074us"`, `'ti''tle'`), las claves con propiedades
  YAML (`!!str title`, `&key title`, `!!merge <<`, `!<tag:yaml.org,2002:merge>`)
  se normalizan a su clave real y una cabecera preservada con claves explícitas
  (`?` / `:`) o claves
  alias o complejas ambiguas se rechaza de forma conservadora. El rechazo
  ocurre antes de adquirir el lock de tarea, por lo que el candidato deja el
  árbol completo idéntico (ficheros, directorios, modos y symlinks) y no crea
  `backlog/.locks`; el oráculo deja ese directorio vacío como residuo de su
  lock helper y se registra aparte. La metadata con anclas/aliases externos que
  no interfiere se conserva y el oráculo la lee igual (escenarios
  `par03-create-edit-preserve` y `par03-anchor-merge-rejection`).
- **Identidad de tareas.** La resolución por prefijo, ceros a la izquierda,
  rutas numéricas y subtareas con puntos coincide con el oráculo; una
  identidad ambigua falla cerrada sin elegir un fichero por orden y sugiere
  `backlog doctor`. `task view` usa la misma resolución estricta.
- **Locks interproceso y fencing de escritura.** El lock de creación usa la
  convención del oráculo (`<git-common-dir>/backlog.md/locks/create` o
  `backlog/.locks/create`) y el lock por tarea `backlog/.locks/task-<id>` se
  adquiere con `mkdir` atómico y falla rápido en contención con el mensaje del
  contrato. La propiedad se sigue por mtime e inodo del directorio (la misma
  convención de directorio que upstream, sin escribir entradas dentro para no
  romper su `rmdir`): un heartbeat cada 2s refresca solo si el inodo y el mtime
  siguen siendo los propios y el mtime tiene menos de la mitad del intervalo
  stale (margen de frescura). La liberación captura el directorio con un
  `rename` atómico a un tombstone privado y solo lo elimina si el inodo y el
  mtime capturados siguen siendo los del holder; si capturó un lock ajeno lo
  restaura con `renameat2(RENAME_NOREPLACE)` y si el destino ya está ocupado
  lo deja en el tombstone, nunca lo borra. Un lock ajeno o vencido no se
  refresca ni se elimina.
  La escritura de un fichero existente usa intercambio atómico
  `renameat2(RENAME_EXCHANGE)` sobre el temporal y el destino: antes del
  intercambio comprueba propiedad del lock y que el SHA-256 de los bytes sea
  la preimagen esperada; tras el intercambio el contenido desplazado queda en
  el temporal y solo se confirma si su SHA-256 sigue siendo la preimagen y el
  lock sigue siendo propio. Si cualquiera falla, intercambia de vuelta de forma
  atómica (restaurando la actualización ajena), elimina su temporal y devuelve
  `TaskChanged` o el error de contención; si el rollback no pudiera completarse
  conserva el contenido desplazado en un fichero
  `.<nombre>.<pid>.<stamp>.conflict` y falla cerrado indicando la ruta. Esto
  cierra la ventana TOCTOU entre comprobar y escribir: un escritor suspendido
  tras la comprobación cuyo lock fue reclamado no puede pisar una actualización
  confirmada sin detectarlo y restaurarla. Los movimientos de ruta (renombrado
  por título, symlink y rollback) usan enlace duro atómico sin reemplazo
  (`hard_link` y retirada del origen) y la escritura final también pasa por el
  intercambio validado. Los documentos comparten la misma primitiva y validan
  la preimagen de su contenido. Los hitos (PAR-06) la comparten también:
  `milestone add` escribe con `create_new` bajo el lock de creación y
  verifica la propiedad después de escribir, y `rename`, `remove` y
  `archive` toman el lock de identidad del hito
  (`backlog/.locks/milestone-<id>`) y escriben el fichero existente con
  preimagen SHA-256 e intercambio atómico, comprobando la propiedad antes y
  después del intercambio; el rollback tras un fallo al actualizar las tareas
  restaura los bytes originales con el mismo intercambio, sin truncar el
  fichero. En creación, `create_new` garantiza
  exclusividad y tras escribir se verifica que el lock de creación siga siendo
  propio: si se perdió, se elimina solo el fichero recién creado cuando su
  inodo y bytes siguen siendo los propios y se devuelve el error de lock
  perdido; una colisión de ruta se traduce al mismo error de contención, de modo
  que no queda un ID duplicado ni se sobrescribe nada. Varios procesos de
  creación obtienen IDs únicos y las ediciones concurrentes nunca pierden la
  actualización del ganador.
  Límites residuales honestos: Rust no reclama locks obsoletos de un proceso
  caído (el oráculo sí); la contención cruzada del lock de creación con timeout
  de 30s no se ejecuta como caso cruzado; el oráculo no coopera con tokens de
  fencing, por lo que si reclama el lock entre el preflight y el intercambio, el
  contenido propio puede quedar visible durante el breve ciclo de dos syscalls
  hasta la restauración atómica, sin pérdida de la actualización confirmada; y
  en una edición que además cambia el título, una pérdida de lock concurrente
  restaura el contenido confirmado en la ruta nueva pero puede dejar la ruta
  renombrada, devolviendo error. El protocolo requiere Linux con
  `renameat2`; un sistema de ficheros que no lo soporte falla cerrado antes de
  modificar el destino.
- **Tareas enlazadas por symlink.** Si el fichero de tarea es un symlink, la
  lectura lo sigue y la escritura atómica se hace sobre el destino real
  conservando el enlace (también al renombrar por cambio de título: se mueve
  el enlace y se actualiza el destino; si la escritura falla y el lock y la
  identidad del enlace siguen siendo propios, el enlace vuelve a su nombre
  anterior), igual que el oráculo. Evidencia: escenario
  `par03-symlink-task` y test de rollback en `task_mutations.rs`.
- **Revisión SHA-256.** `task edit --expected-revision <sha256>` es una
  extensión Hodei: compara el SHA-256 de los bytes releídos bajo lock y
  rechaza la edición obsoleta aunque el cambio externo esté en metadata
  desconocida. El CLI original no expone esta opción; el núcleo upstream sí
  conserva la comprobación de revisión interna.
- **Interoperabilidad de locks (caracterizada).** Cuatro casos cruzados
  reales demuestran exclusión mutua y recuperación stale: un lock de
  `proper-lockfile` del oráculo bloquea a Rust, un lock Rust bloquea al
  oráculo con el mensaje de contención esperado, un lock Rust retenido 11s
  (más que `stale=10s`) sigue bloqueando al oráculo gracias al heartbeat de
  mtime, y un lock Rust envejecido es reclamado por el oráculo sin que el
  holder obsoleto borre el lock del nuevo propietario y con rechazo
  `TaskChanged` de la revisión obsoleta. Evidencia:
  `compat/evidence/hdb-5/lock-interop.json`. Limitaciones explícitas: no se
  declara coexistencia simultánea de dos escritores; Rust no reclama locks
  obsoletos dejados por un proceso caído (el oráculo sí aplica recuperación
  stale sobre el directorio vacío), por lo que puede requerir limpieza manual o
  del oráculo; la contención cruzada del lock de creación (timeout de 30s) no
  se ejecuta como caso cruzado. La ventana exacta entre preflight e intercambio
  se demuestra con tests unitarios deterministas en `locks.rs` y `mutate.rs`.
- **CRLF y divergencia de integridad observada.** El candidato conserva
  CRLF y bytes ajenos exactos; el oráculo mezcla finales de línea de campos
  propios con el contenido y elimina una línea en blanco. Ambos programas leen
  el resultado del otro con los mismos campos/IDs (escenario
  `par03-crlf-semantic`, `PASS`), pero el comparador ordinario de texto no ve
  la diferencia de bytes: `par03-raw-observer-divergence` falla solo en el
  observador `raw_files` y deja constancia en
  `compat/evidence/hdb-5/raw-observer-divergence.json`.
- **Roundtrip y casos bridge (rust-anything).** Los casos aptos para bridge
  están registrados en `compat/pilot/par03-bridge-cases.json` con inputs
  representativos, comparación de mensajes y huecos declarados (revisión CLI,
  heartbeat de locks, resolución de lectura de anchors/merge que sobrescriben
  campos propios, rechazo fail-closed YAML en campos propios/merge (incluido
  merge transitivo y secuencias de bloque al mismo nivel), rollback de
  renombrado symlink y valores YAML no
  representables en JSON normalizado). El roundtrip cruzado de metadata
  desconocida, anclas/aliases preservados, CRLF, Markdown fuera del cambio y
  árbol completo idéntico del candidato en rechazos está en
  `compat/evidence/hdb-5/roundtrip.json`; la política de symlinks se verifica
  en el escenario `par03-symlink-task`; la ejecución de los tests del workspace
  en la revisión revisada queda atribuida en
  `compat/evidence/hdb-5/workspace-tests.json` y su log, con el árbol limpio
  comprobado incluyendo ficheros sin seguimiento.

Límites de este corte: checklists interactivos, comentarios y lotes avanzados
pertenecen a PAR-04/HDB-6; la reclamación stale de locks en Rust y la
contención cruzada del lock de creación quedan como pendientes explícitos de
la paridad comprometida; el asistente interactivo de `config`, la TUI y las
superficies API/MCP pertenecen a tareas posteriores. Tests:
`crates/hodei-boards/tests/task_mutations.rs` y
`crates/hodei-boards/tests/lock_interop.rs` (activado por variables de
entorno para el laboratorio). Escenarios: `compat/scenarios/par03-*.json`.

## Corte local PAR-04 (2026-12-16)

El binario completa la edición de contenido de tareas sobre el oráculo fijado
(HDB-6), manteniendo la escritura preservadora de PAR-03:

- **Criterios AC/DoD indexados.** `--ac`, `--remove-ac`, `--check-ac`,
  `--uncheck-ac`, `--acceptance-criteria`, `--clear-ac` y sus equivalentes
  `--dod`/`--remove-dod`/`--check-dod`/`--uncheck-dod` conservan índices
  `#n` y estado `[ ]`/`[x]`. La sustitución con `--acceptance-criteria`
  reutiliza por texto normalizado el check previo del ítem equivalente; añadir
  asigna el siguiente índice máximo+1; quitar y reindexar deduplica índices en
  el orden de petición. Los errores de índice usan el mensaje del oráculo con
  `Available indexes: #a-#b.` o `No acceptance criteria are defined.` /
  `No Definition of Done items are defined.` y guían a `task view --plain` o
  `task edit --help`. En `task create`, `definition_of_done` de
  `backlog/config.yml` aporta ítems por defecto y `--no-dod-defaults` los
  omite; `--ac`/`--dod` por defecto no inventan criterios.
- **Marcadores, fences y ejemplos.** El port de `structured-sections.ts`
  interpreta CommonMark (fences de backtick/tilde, fences en listas, bloques
  HTML) para no romper líneas en blanco ni usar ejemplos de marcadores dentro
  de fences como frontera de sección editable. Las líneas de marcador propio
  completas en el valor de una sección se rechazan antes de escribir con
  `<Título> content cannot contain the reserved marker line "...". Indent it
  with a space to include it as literal text.`; las menciones inline, las
  líneas indentadas y los marcadores de otras secciones dentro de fences se
  aceptan como texto literal y se conservan al añadir contenido después.
  Las secciones legacy sin marcadores (`## Acceptance Criteria`,
  `## Implementation Plan`, `## Implementation Notes`) se migran al formato
  con sentinelas cuando se editan, preservando bloques ajenos.
- **Plan, notas, comentarios y resumen final.** `--plan`/`--append-plan`,
  `--notes`/`--append-notes`, `--final-summary`/`--append-final-summary`
  y `--clear-final-summary` conservan la diferencia entre sustituir, añadir y
  limpiar; las secciones ausentes se insertan en el orden de
  `serializeTask` (descripción, AC, DoD, plan, notas, comentarios, resumen
  final). `--comment` añade comentarios delimitados con índice, autor
  opcional (`--comment-author`) y fecha UTC del contrato; el cuerpo y el
  autor rechazan marcadores de comentario y líneas delimitadoras `---`.
- **Lotes mixtos.** `task edit <id> [id...]` acepta varios IDs: deduplica
  equivalentes como upstream (`1`, `01`, `TASK-1`), aplica los cambios a
  cada tarea válida y reporta los fallos sin deshacer los éxitos (no es
  all-or-nothing). Imprime `Updated task <id>` por éxito y
  `Failed to update <id>: <mensaje>` por fallo, con exit 1 si alguno falla
  (`No changes were applied.` solo cuando no se aplicó ninguno). Se rechaza
  un lote con flags por tarea (`--title`, `--description`/`--desc`,
  `--plan`, `--notes`, `--final-summary`, `--comment`, `--ordinal`,
  `--modified-file`, operaciones de AC/DoD y equivalentes) o sin ningún flag
  de campo, con los mensajes del oráculo. `--plain` en lote muestra la vista
  de cada tarea actualizada.
- **Interoperabilidad original ↔ Rust (AC6).** El oráculo fijado puede seguir
  editando criterios y contenido producidos por Rust y viceversa sin migración
  ni pérdida de campos: metadata desconocida (`custom_field: keep-me`),
  índices/checks, plan, notas, resumen final y autor/fecha de comentarios se
  conservan, y ambos programas leen el fichero final con vistas `--plain` y
  `--json` idénticas.
- **Evidencia versionada.** Fixtures `compat/fixtures/par04-editorial`
  (secciones completas, fence con ejemplos de marcadores, tarea legacy y
  `custom_field`), `par04-batch` (tarea normal, tarea anclada para forzar
  fallo parcial de actualización y tercera tarea) y `par04-app` (copia para
  `app record`). Escenarios `compat/scenarios/par04-content-edit.json`
  (41 pasos) y `par04-batch.json` (16 pasos). Recibos:
  `compat/evidence/hdb-6/scenarios.json` (suite completa contra el oráculo),
  `roundtrip.json` (AC6 en ambos sentidos),
  `app-record-replay.json` (RA2-01: 19 casos de `app record` replicados
  19/19 contra original y candidato), `workspace-tests.json` y su log.
  Scripts: `compat/runner/check_hdb6_scenarios.py`,
  `check_hdb6_roundtrip.py`, `check_hdb6_app.py` y
  `check_workspace_tests.py --output compat/evidence/hdb-6/workspace-tests.json`.
- **Límites de este corte.** El oráculo interpreta un encabezado
  `## Acceptance Criteria` completo dentro de un fence como sección de
  checklist editable (comportamiento upstream reproducido; los fixtures de
  marcadores usan ejemplos sin encabezado para no presentar esa rareza como
  contrato de AC2). Una sección `## Comments` sin sentinelas
  `<!-- COMMENTS:BEGIN -->` no se parsea en `task view` y al añadir el
  primer comentario se normaliza al formato delimitado con sentinelas, igual
  que upstream. El lote actualiza cada tarea bajo su propio lock: no es una
  transacción atómica entre tareas (el éxito parcial es el contrato). Se
  mantiene la divergencia CRLF de bytes de PAR-03 y la vista de una tarea con
  ancla YAML en `title` muestra el ancla en el candidato (fuera del alcance
  de PAR-04). Tests nuevos: `crates/hodei-boards-backlog/src/structured.rs`
  (unitarios) y `crates/hodei-boards/tests/task_content_edit.rs`
  (integración CLI).

## Corte local PAR-10 (2026-12-16)

El binario incorpora la gestión de documentación Markdown del oráculo por ID
(`doc-N`) y por ruta relativa a `backlog/docs` (selector `./ruta.md` para
ficheros ordinarios):

- **Superficie documental.** `doc create`, `doc update`, `doc view`,
  `doc list`, `doc archive`, `doc restore` y `doc delete`. Los documentos
  managed residen en `backlog/docs`
  (y `backlog/archive/docs` archivados) con frontmatter `id`, `title`,
  `type`, `created_date`, `updated_date` y `tags`; los Markdown sin ID se
  descubren como ficheros y solo admiten edición de título y cuerpo, igual
  que el oráculo.
- **Rutas y selectores.** `create`/`update -p` aceptan subcarpetas relativas
  (se crean directorios) y rechazan rutas absolutas o con traversal antes de
  escribir. El selector `./ruta.md` obliga a fichero; una ruta sin `./` o un
  ID resuelven la identidad canónica (`doc-1`, `1`, `DOC-0001`), fallan
  cerrado si hay ambigüedad y `doc list` ordena por título y luego ruta con
  la paginación y el footer del contrato.
- **Preservación y ciclo de archivo.** `update` conserva la metadata ajena del
  frontmatter como fuente cruda, los cortes CRLF/BOM del fichero y el cuerpo
  no modificado; los campos propios se serializan con el formato del oráculo.
  Un documento archivado es de solo lectura: `doc view` lo marca, `update`
  se rechaza y solo `restore`/mover/eliminar operan; el ID archivado reserva
  la numeración y `delete` lo libera. `archive`/`restore` fallan si la ruta
  destino ya está ocupada.
- **Locks por identidad estable.** Las ediciones adquieren
  `backlog/.locks/document-<id>` (o el nombre hasheado
  `document-<sha256(file:<ruta>)>` para ficheros) antes de resolver el fichero
  que puede renombrarse; una edición concurrente falla cerrada con el mensaje
  del contrato, sin escribir otro registro ni recrear rutas antiguas. La
  interoperabilidad con `proper-lockfile` del oráculo está acreditada en ambas
  direcciones para IDs y ficheros. Limitaciones heredadas: Rust no reclama
  locks obsoletos (fail-closed), no se declara coexistencia simultánea y el
  lock de creación con timeout de 30s no se cruza entre implementaciones.
- **Puerto de records con raíz explícita (AC6).** `DocumentStore::from_roots`
  en `crates/hodei-boards-backlog/src/documents.rs` liga las reglas de
  documentos a un `project_root`, nombre de directorio y `backlog_path`
  explícitos sin exigir `ProjectContext` ni inicializar el proyecto local,
  reutilizable por futuros workspaces. `content_record_lock_path`/`_name`
  exponen la convención de lock compartida.
- **Evidencia.** Escenarios `compat/scenarios/hdb7-doc-*.json` contra el
  oráculo fijado, recibo `compat/evidence/hdb-7/receipt.json`, roundtrip
  cruzado `compat/evidence/hdb-7/roundtrip.json`, interoperabilidad de locks
  `compat/evidence/hdb-7/document-lock-interop.json` y tests del workspace en
  `compat/evidence/hdb-7/workspace-tests.json`. Tests:
  `crates/hodei-boards/tests/doc_mutations.rs` y
  `crates/hodei-boards/tests/document_lock_interop.rs` (activado por variables
  de entorno del laboratorio). Guion reproducible:
  `compat/runner/hdb7_receipt.py`.

Límites de este corte: el asistente interactivo, la TUI y las superficies
API/MCP quedan en tareas posteriores; el parser YAML propio
cubre los casos observados y las construcciones exóticas no ejercitadas pueden
divergir; la ayuda `--help` mantiene el estilo conciso del producto.

## Extensiones portables EXT-01 (2026-12-17)

El trabajo puede viajar entre el original Backlog.md, Rust local y el servicio
Hodei conservando identidad y procedencia sin alterar el formato de baseline:

- **Namespace versionado mínimo.** Un único bloque de frontmatter `hodei:`
  (`schemaVersion: 1`, namespace `hodei-boards/extension`) que el baseline no
  conoce y preserva como frontmatter desconocido. Solo versiona lo que Boards
  consume: `identity` (`account`, `sourceId`, `taskId`, `incarnation`),
  enlaces tipados `work-item`/`evidence` con `provenance` y `revision`
  (obligatoria en evidencia) y campos de planificación opcionales (`team`,
  `workType`, `iteration`). No es un modelo genérico de propiedades.
- **Identidad e iteración.** La encarnación es un token persistente guardado en
  el bloque, nunca un identificador de worker, proceso, sesión, réplica o
  reinicio. La identidad liga `account`, `sourceId` y el `taskId` visible al
  destino: un bloque o documento que nombra otra tarea falla cerrado tanto en
  exportación como en importación. Dos fuentes homónimas o dos encarnaciones de
  un ID reutilizado producen claves de ámbito distintas (`evidenceScopeKey`) y
  un conflicto de fuente falla cerrado. Mover el proyecto o reiniciar/reindexar
  conserva la identidad; el proyecto es una relación reorganizable. La
  revisión de contenido es el SHA-256 de los bytes completos del fichero,
  separada de la identidad. Si la tarea no persiste encarnación, la exportación
  declara la ambigüedad en lugar de inventarla.
- **Versiones desconocidas.** Un bloque con `schemaVersion` distinta de 1 se
  preserva en crudo y no se interpreta; nunca se deriva autorización de él. El
  import exige que `schemaVersion` y `namespace.version` (cuando están) sean
  enteros exactos iguales a 1, sin truncar ni aceptar cadenas o flotantes; que
  el identificador `schema` sea el que produce esta versión
  (`hodei-boards/extension-export@1`) y que `namespace` sea un objeto con el
  nombre y la versión esperados. Cualquier otro identificador de versión o de
  namespace falla cerrado, y también si la tarea destino ya lleva un bloque
  desconocido o no parseable, en lugar de sobrescribirlo.
- **Política de portabilidad.** Secretos, tokens, leases, fencing, claims
  activos y ACL autoritativas se omiten por política en todo el frontmatter
  ajeno (incluidas claves anidadas), en el bloque crudo exportado y en las
  formas YAML que también pueden llevarlos: escalares de bloque (`token: |`,
  `token: >`), colecciones flow repartidas en varias líneas
  (`approval: {state: ok,` + línea siguiente con `token: …}`) y mapas flow
  dentro de secuencias (`- {safe: yes, token: …}`). **La política de
  nombres es una lista cerrada de nombres de autoridad**: un campo se redacta
  si su nombre coincide con un nombre listado (tokens, secretos,
  credenciales, claves de acceso, cookies, passphrases, leases, fencing,
  claims, permisos, roles, principales, claves SSH y de cifrado, `jwt`,
  `bearer` y `auth`) o si termina en uno de ellos en un límite de palabra,
  de modo que los compuestos (`secret_access_key`, `access_key`,
  `session_cookie`, `password_hash`, `passphrase`, `api_token`,
  `x-api-key`, `ssh_key`, `encrypt_key`) también se redactan. **Quedan
  fuera los nombres que no están en la lista** (`session_id`, `auth_key`,
  `signing_cert`…) y **todo el texto libre** (comentarios, prosa del cuerpo
  y valores de campos no nombrados), que no se inspecciona; tampoco una
  `key`, un `hash` o una `session` sueltos. Las palabras que sólo
  terminan con un nombre listado no se confunden con autoridad: `release`,
  `reclaim` y `acclaim` son campos ordinarios. El informe lista la ruta de
  cada campo omitido (`frontmatter.approval.token`, `extension.extra.token`,
  …) y los valores se sustituyen por `'[REDACTED]'`. La tarea en disco
  conserva sus campos ajenos byte a byte (no es una exportación).
- **Informe determinista.** `extension export <id> --account <account>
  --source-id <sourceId> --json` produce un documento estable con
  `report.preserved`, `report.omittedByPolicy` y
  `report.notRepresentable`, y `extension import <id> --input <file> --json`
  valida el documento, su versión estricta y la identidad ligada a la tarea
  destino, escribe el bloque con la misma mutación preservadora y falla cerrado
  ante versión desconocida, identidad incompleta o bloque previo no
  reemplazable. El import contrasta `account` y `sourceId` del documento con
  los flags del comando (`--account`, `--source-id`) o, si los hay, con la
  identidad registrada en la tarea destino; no verifica la pertenencia contra
  un registro externo de cuentas. Un documento sin bloque `namespace` se
  acepta, pero su versión sigue blindada por `schemaVersion` y por el
  identificador `schema`. El import sustituye el bloque `hodei:` de la tarea
  por el del documento importado: los campos que el modelo tipado no gestiona
  y que ya existían se reportan en `report.droppedByReplacement` (por ejemplo
  `existing.extension.reviewed_by`) y los que son autoridad en
  `report.omittedByPolicy`, de modo que la pérdida nunca queda oculta. Un
  import repetido no reescribe el fichero.
- **Evidencia.** `compat/scenarios/ext01-extension-task-preserve.json` compara
  oráculo y candidato sobre una tarea con bloque `hodei:`, campos desconocidos
  y sección extra; `compat/runner/hdb8_receipt.py` reúne el escenario y los
  casos de round-trip, identidad, versión desconocida, política/import,
  hardening (política, identidad, versión estricta, import sobre bloque
  desconocido) y formas YAML con secretos en
  `compat/evidence/hdb-8/receipt.json`. El recibo declara en
  `limitations` los límites de la política (lista cerrada de nombres, texto
  libre no inspeccionado, comparación de identidad en el import y cobertura de
  las formas YAML). Tests:
  `crates/hodei-boards/tests/extension.rs` y las pruebas de
  `hodei-boards-core`/`hodei-boards-backlog`.

Límites explícitos: la asignación de una encarnación nueva a una tarea que no
la tiene no forma parte de esta superficie (se declara la ambigüedad); la
omisión por política no borra campos ajenos existentes del fichero de tarea y
solo redacta el documento portable exportado; la política de nombres es una
lista cerrada, así que los nombres ajenos a la lista y el texto libre no se
redactan; el import contrasta `account` y `sourceId` solo con los flags del
comando o con la identidad registrada en la tarea destino; el import
sustituye el bloque `hodei:` de la tarea y reporta los campos que no puede
representar en lugar de conservarlos; la lectura del bloque crudo por
el original depende de que el baseline preserve frontmatter desconocido,
comportamiento verificado por el escenario.

## Corte local PAR-05 (2026-12-17)

Ciclo de vida completo de borradores y tareas con enlaces consistentes
(HDB-9), con paridad contra el oráculo fijado:

- **Borradores.** Viven en `backlog/drafts` y `backlog/archive/drafts`.
  `task create --draft` y `task create --status Draft` crean borradores;
  `draft list|create|view|edit|archive|promote` y `task demote` completan el
  ciclo. Cada guardado de borrador canonicaliza el nombre de fichero
  (`<id> - <título saneado>.md`), igual que el oráculo, preservando
  frontmatter desconocido, secciones, metadata de extensión y marcadores.
- **draft→task→draft.** `draft promote` asigna el siguiente ID de tarea y
  actualiza `id` y `status` del propio registro; no reescribe las
  referencias entrantes que apuntan al ID de borrador (una dependencia como
  `DRAFT-1` permanece igual tras promover, igual que en el oráculo).
  `task demote` devuelve la tarea a borrador conservando su estado original y
  metadata, elimina de la tarea las referencias propias y libera el ID de
  tarea para reutilización posterior.
  Las dependencias de tareas y borradores se reescriben de forma consistente.
- **Archivo y restauración.** `task archive` mueve la tarea conservando bytes,
  ID y estado, y la marca como registro de solo lectura (la edición falla
  cerrado); `task restore` la devuelve al tablero con los mismos valores.
  Repetir archive/restore es idempotente.
- **Borrado seguro.** `task delete` rechaza tareas activas y tareas con
  subtareas (en `tasks`, `archive/tasks` o `drafts`). Cuando procede, limpia
  dependencias y referencias entrantes en tareas y borradores bajo los locks
  de todos los registros afectados, en orden determinista.
- **Reserva de IDs vía puerto Git.** `GitPort` de solo lectura consulta
  `git worktree list --porcelain` (worktrees locales hermanos) y los nombres
  de fichero de `tasks`, `archive/tasks` y `completed`; con
  `filesystem_only: true` no consulta Git. La ausencia global de conflictos
  entre ramas/remotos no se promete antes de PAR-08.
- **Contención y fallo intermedio.** Los borradores usan locks
  `draft-draft-<n>` y las tareas `task-task-<n>`; la contención falla sin
  cambiar ficheros. Si la limpieza de referencias falla a mitad (p. ej.
  directorio de archivo sin permiso de escritura), el comando sale con código
  1, conserva el único ejemplar válido y el mensaje identifica los efectos ya
  aplicados (`references were already removed from <ID>`) sin devolver éxito
  falso.
- **Superficies y alias.** `task archive|restore|delete|demote` y los
  subcomandos `draft` con alias `tasks`; salidas plain/JSON (`draft list
  --json` con `kind: "draft-list"` y `nextSkip`); errores de argumentos y
  estados. `task complete` queda retirado (mensaje de error que remite a
  `backlog task archive <id>`, exit 1) como en el oráculo.
- **Evidencia.** Escenarios `compat/scenarios/hdb9-*.json` frente al oráculo,
  tests `crates/hodei-boards/tests/task_lifecycle.rs` y recibo versionado en
  `compat/evidence/hdb-9/receipt.json` generado por
  `compat/runner/hdb9_receipt.py` (10 escenarios + worktree GitPort, fallo
  parcial de delete y demote, e inventario PAR-05).

Límites explícitos: el auto-commit Git ya está entregado en el corte local
PAR-07; la lectura/escritura entre ramas o remotos pertenece a PAR-08; los
locks de Rust son fail-closed y no
reclaman locks obsoletos (HDB-5); `--help` mantiene el estilo conciso y no
replica la ayuda de commander; `draft view` de ID inexistente sale con 0 y
aviso en stderr como el oráculo; el fallo parcial con `chmod 555` en el
oráculo produce un `EACCES` crudo, mientras el candidato aplica el contrato
AC5 identificando efectos ya aplicados; MCP/HTTP/UI de drafts quedan fuera de
este corte.

## Corte local PAR-11 (2026-12-17)

Decisiones de proyecto y preguntas de tareas con paridad contra el oráculo
fijado (HDB-10):

- **Decisiones de proyecto.** Viven en `backlog/decisions` y
  `backlog/archive/decisions`. `decision create|edit|view|list|archive|restore|delete`
  escribe ficheros Markdown con frontmatter preservado, secciones gestionadas
  (`Context`, `Decision`, `Consequences`, `Alternatives`) con marcadores y
  migración legacy, estados configurables (`decision_statuses` en config;
  `config set decisionStatuses` rechazado como en el oráculo), supersesión
  (`--superseded-by`), aviso de solo lectura al archivar, paginación
  (`--skip`, `--max-count`) y salidas `--plain`/`--json` versionadas.
- **Preguntas y respuestas.** `task ask <id> <question> [--author]` y
  `task answer <id> <number> <answer> [--author]` numeran `Qn`, registran
  autor y fecha, rechazan preguntas inexistentes y respuestas repetidas, y
  escriben la sección `Questions & answers` con citas Markdown. `needsFeedback`
  se deriva de las preguntas abiertas en `task view --json` y alimenta el
  filtro compartido `task list --needs-feedback` (también JSON).
- **Promoción idempotente y recuperación.** `task promote-answer <id> <n>`
  crea la decisión (título/contenido sugeridos o `--title`/`--decision`),
  enlaza la pregunta con `Decision: <id> <!-- promotion: <uuid> -->` y
  persiste `source_question` y `answer_promotion` en la decisión. Repetir la
  promoción devuelve la misma decisión sin sobrescribir ediciones; si la
  publicación quedó pendiente (`Promoting to:`) se recupera el vínculo sin
  duplicar decisiones. Los IDs reutilizados (tarea o decisión) no revinculan
  respuestas antiguas ni muestran procedencia obsoleta.
- **Interoperabilidad y evidencia.** La metadata de workspace
  (`source_project`, `source_decision`, `source_question`, `answer_promotion`
  y campos ajenos) se conserva byte a byte en edición, archivado y
  restauración. Escenarios `compat/scenarios/hdb10-*.json` frente al oráculo,
  tests `crates/hodei-boards/tests/decisions_questions.rs` y unitarios de
  `hodei-boards-backlog`, y recibo versionado en
  `compat/evidence/hdb-10/receipt.json` generado por
  `compat/runner/hdb10_receipt.py` (9 escenarios + recuperación interrumpida,
  reutilización dinámica de IDs e inventario PAR-11).

Límites explícitos: el fallo inyectado entre publicación y vínculo se cubre
con el test unitario `promotion::tests::interrupted_link_recovers_without_duplicates`;
la resolución entre proyectos remotos de un scope workspace futuro y las
superficies MCP/HTTP/UI/TUI quedan para PAR-12/PAR-13/PAR-14/PAR-15/PAR-16; `--help` mantiene
el estilo conciso y no replica commander; el parser YAML propio cubre los
casos observados y la decisión sin frontmatter, pero todavía no rechaza todo
lo que `js-yaml` rechaza (frontmatter YAML inválido): es el gap N1 declarado
en el recibo y en `compat/README.md`; los locks de decisiones/preguntas son
fail-closed (HDB-5).
## Corte local PAR-06 (2026-12-17)

Superficie de planificación con paridad contra el oráculo fijado (HDB-11):

- **Readiness y grafo.** `task list --ready` exige el primer estado
  configurado y todas las dependencias resueltas y completadas; pendientes,
  faltantes y ambiguas bloquean y se explican por separado en texto y JSON.
  Una tarea archivada solo satisface la dependencia si su estado es terminal, y
  los ciclos conservan nodos y aristas del grafo original. La readiness se
  calcula siempre sobre el corpus completo: una lista filtrada o recortada
  nunca recalcula el veredicto.
- **Subtareas, orden y ventanas.** `--parent` resuelve el padre fail-closed
  (vacío, inexistente o ambiguo) y filtra sus hijas; el orden
  ordinal/prioridad/ID y la configuración no inglesa (`priorities`,
  `statuses`) se respetan antes de `--limit`, `--max-count`, `--skip` y
  `--count`, con el pie `Showing ... Next: ...` y los campos `total` y
  `nextSkip` en JSON cuando la lista queda cortada.
- **Hitos en ficheros.** `milestone add|list|rename|remove|archive` (alias
  `milestones`) gestiona `backlog/milestones` y `archive/milestones` con
  `due_date` keep/clear/set, actualización de tareas en rename y tratamiento
  clear/keep/reassign en remove (con rollback ante error). `task create` y
  `task edit --milestone` resuelven ID, título o alias exactos y conservan el
  valor recortado si no existe; `task list --milestone` aplica coincidencia
  difusa aproximada. Los ficheros son la única autoridad editable:
  `config set milestones` se rechaza y `config get milestones` los lista.
  Los escritores de hitos siguen el mismo protocolo de escritura que las
  tareas y los documentos: `add` toma el lock de creación, escribe el
  fichero con `create_new` y comprueba después que el lock sigue siendo
  propio; `rename`, `remove` y `archive` toman el lock de identidad del
  hito (`backlog/.locks/milestone-<id>`) y la escritura del fichero existente
  se hace con preimagen SHA-256 e intercambio atómico, de modo que un fallo
  de escritura deja el fichero con su contenido original en lugar de
  truncarlo. El movimiento al archivo usa enlace duro sin reemplazo, que no
  sobrescribe un destino existente.
- **Due-date.** `task create`/`task edit --due-date` acepta fecha con hora o
  offset y la normaliza al día, valida el calendario real y rechaza el
  conflicto con `--clear-due-date`.
- **Evidencia y límites.** Los escenarios `compat/scenarios/hdb11-*.json`,
  los fixtures `compat/fixtures/hdb11-*`, el recibo
  `compat/evidence/hdb-11/receipt.json` (generado por
  `compat/runner/hdb11_receipt.py`) y
  `crates/hodei-boards/tests/planning.rs` cubren los AC. El rechazo global de
  `task list` ante IDs duplicados en el corpus pertenece a PAR-19/HDB-14;
  `--help` no se compara; el auto-commit Git (PAR-07/HDB-12) queda fuera y las
  superficies HTTP/MCP/UI/TUI de hitos pertenecen a PAR-12/PAR-13/PAR-14/PAR-15/PAR-16.

## Corte local PAR-08 (2026-12-17)

El port lee las ramas que contienen backlog y mantiene vistas en vivo con
cancelación correcta, sin alterar las superficies que ya existían.

- **Vistas en vivo.** `hodei-boards task list --json --watch` emite documentos
  JSON completos y pretty concatenados, uno por cambio, y solo cuando el
  documento cambia. El primer documento es idéntico a la salida de
  `hodei-boards task list --json`. La detección de cambios compara el tamaño
  y las tres marcas de tiempo de cada entrada (modificación, creación y cambio
  de inodo) con precisión de nanosegundos, como los milisegundos de upstream:
  un cambio de igual tamaño dentro del mismo segundo se detecta, y una copia
  que conserva la marca de modificación sigue siendo detectable por la marca
  de cambio de inodo.
- **Ciclo de vida.** `SIGINT` devuelve 130 y `SIGTERM` devuelve 143; un pipe
  cerrado termina el watcher sin error; el proceso que inició el watcher
  termina con él. El consumo lento aplica contrapresión: como máximo hay una
  escritura en vuelo y un snapshot pendiente, nunca una cola.
- **Lectura de ramas.** `hodei-boards branch list [--json]` muestra las fuentes
  de trabajo: la copia de trabajo y las ramas locales y remotas dentro de la
  ventana `active_branch_days`. Las fuentes que no son la copia de trabajo son
  de solo lectura. La rama actual no se lista como fuente `local-branch`
  porque sus ficheros ya se leen de la copia de trabajo, igual que upstream; y
  con `active_branch_days <= 0` o un valor no numérico no se lee ninguna otra
  rama, como upstream (un valor inválido no vuelve al valor por defecto).
  Las tareas se agrupan por identidad de ID más ruta normalizada, de modo que
  dos copias con el mismo ID y título distinto no se colapsan; las copias
  renombradas se enlazan cuando comparten la fecha de creación al segundo y no
  duplican rutas dentro de la misma rama. Las copias archivadas y completadas
  participan en la resolución del ciclo de vida pero no se publican como tareas
  activas, y `drafts` y `archive/drafts` se ignoran; los ficheros de rama se
  filtran por el prefijo de tarea configurado en el nombre de fichero, igual
  que `extractConfiguredTaskId` de upstream. La precedencia entre versiones de
  una misma tarea sigue la estrategia `most_progressed` de upstream: gana el
  estado que aparece más tarde en la lista `statuses` de la configuración; en
  empate gana la copia de trabajo editable, después la modificación más
  reciente del fichero (fecha del último commit que lo toca en una rama, mtime
  en la copia de trabajo) y finalmente la clave de registro. La opción
  `check_active_branches` se respeta: con `false` la vista lee solo la copia de
  trabajo, como upstream, que no consulta las otras ramas; con `true` la
  lectura de ramas está activa.
- **Índice reconstruible.** El índice de ramas se reconstruye desde Git en
  cada lectura, así que se puede borrar y volver a construir sin perder
  tareas; la reconciliación entre dos índices detecta un cambio externo que
  el watcher no observó.
- **Superficies intactas.** `task list` y `task view` siguen leyendo solo la
  copia de trabajo, con el mismo mensaje que upstream cuando una tarea existe
  únicamente en otra rama.

Evidencia: `compat/scenarios/hdb13-*.json` (incluidos
`hdb13-window-invalid` y `hdb13-draft-completed-isolation`) y
`python3 -B compat/runner/hdb13_receipt.py` (recibo en
`compat/evidence/hdb-13/receipt.json`); los casos auditados comparan con
`board export` del oráculo fijado la precedencia `most_progressed` y la
frontera de identidad, ciclo de vida, prefijo y ventana inválida. El instrumento
nombrado por AC7 se ejecuta con `python3 -B compat/runner/hdb13_record_replay.py`
sobre los casos
PAR-08 en repositorios Git efímeros (recibo en
`compat/evidence/hdb-13/app-record-replay.json`); su alcance y sus límites
están declarados en ese recibo.

## Corte local PAR-09 (2026-12-17)

El port busca y filtra tareas, documentos y decisiones con el mismo ranking,
el mismo orden base del corpus y la misma agrupación y ventana que el snapshot
fijado, sin diferencias ocultas de relevancia.

- **Superficie `search`.** `hodei-boards search [query] [--plain|--json]`
  busca en la copia de trabajo. La salida de texto agrupa por tipo y muestra
  el score invertido con tres decimales; el JSON publica `schemaVersion` 1,
  `kind` `search`, `results` con `type` y `data`, y `total`/`nextSkip`
  solo cuando la lista queda cortada. La salida de texto agrupa por tipo antes
  de aplicar `--skip` y `--max-count`, de modo que la ventana corta la lista
  agrupada (`Tasks:`, `Documents:`, `Decisions:`) y no el ranking; el JSON
  conserva el orden de relevancia. Admite `--type`, `--task-type`,
  `--status`, `--exclude-status`, `--priority`, `--project`,
  `--modified-file`, `--limit`, `--max-count`, `--skip` y `--count`.
- **Orden del corpus.** Las tareas se leen ordenadas por ID numérico como
  `sortByTaskId`/`compareTaskIds` del snapshot (prefijo alfabético,
  segmentos decimales, sufijos y ceros a la izquierda); dos tareas con el
  mismo título y cuerpo empatan en Fuse y conservan ese orden (`TASK-2` antes
  de `TASK-10`). Los documentos se ordenan por título y las decisiones por
  ID, igual que en el original.
- **Superficie `doc search`.** `hodei-boards doc search <query>`
  [--limit N] [--max-count N] [--skip N] [--count] busca documentos con el
  mismo índice compartido y devuelve la fila del documento con su score, su
  ruta y la consulta que lo abre (`View: backlog doc view <selector>`); los
  documentos gestionados añaden además su tipo y sus etiquetas. Es de solo
  lectura y su ranking es el de `search`.
- **Un solo dueño de la búsqueda y de los filtros.** El texto buscable de
  una tarea, las keys y sus pesos, el índice y el matcher compartido de
  filtros (`matches_task_filters` en `hodei-boards-backlog::search`) viven en
  `hodei-boards-backlog`. `task list` valida los valores configurados y
  aplica ese mismo matcher para estado, exclusión de estado, asignado,
  prioridad, tipo, proyecto, etiquetas y `--needs-feedback`; el matcher de
  hitos, la preparación y la igualdad de IDs también viven en ese crate.
  `task list --search` usa el mismo índice, así que la consulta y los
  filtros significan lo mismo en toda superficie.
- **Ranking de Fuse.** El núcleo es un port Rust de Fuse.js v7.5.0
  (Apache-2.0) con las claves, los pesos, `threshold` 0.35, `ignoreLocation`
  e `includeMatches` del snapshot; el texto se indexa en unidades UTF-16
  para que los rangos publicados sean los del original. Del ejemplo
  `fuse-rs` de rust-anything solo se reutiliza la forma del algoritmo: el
  adaptador `withRust` no se usa porque delega objetos, keys ponderadas e
  `includeMatches` al Fuse original.
- **Filtros.** Los labels de `task list --labels` exigen todas las etiquetas
  y el matcher compartido usa `any` por defecto, como en el snapshot; los
  filtros de tipo, proyecto, prioridad, asignado, ficheros modificados y
  padre conservan su semántica, y el estado conserva la del snapshot: en
  `search` no se valida, acota solo las tareas y deja intactos los
  documentos y las decisiones. `task list --exclude-status` valida los
  estados configurados como el original y compara el asignado por su valor
  exacto; un `--status` formado solo por comas deja las tareas fuera sin
  tocar documentos ni decisiones.
- **Paridad de los argumentos.** `--task-type` y `--project` solo filtran
  tareas: sin `--type task` (o sin `--type`) el comando falla con exit 1 y
  el mensaje del original. Cada `--type` es un valor exacto, repetible y sin
  comas ni recorte; un valor no soportado avisa con el texto literal y, si no
  queda ningún tipo soportado, cae al conjunto completo. `search` y
  `doc search` aceptan `--` para cerrar las opciones y `doc search` toma
  valores cortos pegados (`-l1`) y exige el argumento de consulta con el
  error de uso del original. `--count` no se combina con `--json`: falla con
  exit 1 y el mensaje exacto del snapshot. `--limit`, `--max-count` y
  `--skip` aceptan solo dígitos (`--limit` y `--max-count` exigen un entero
  positivo sin signo ni cero inicial; `--skip` admite cero y ceros a la
  izquierda) y aceptan enteros enormes con el resultado del original; un valor
  inválido falla con exit 1 y el mensaje exacto (`... must be a positive
  integer (1 or greater). Try 'backlog ... --help' for options.` o su
  variante de `--skip`).

Evidencia: `compat/scenarios/hdb15-*.json` y
`python3 -B compat/runner/hdb15_receipt.py` (recibo en
`compat/evidence/hdb-15/receipt.json`).

## Corte local PAR-07 (2026-12-17)

Escritura con Git, worktrees y callbacks sin mezclar efectos (HDB-12), con
paridad contra el oráculo fijado:

- **Gate de auto-commit.** El commit automático solo ocurre con
  `auto_commit: true`, `filesystem_only: false` y un repositorio Git bajo la
  raíz del proyecto. Con cualquiera de las tres condiciones sin cumplir no se
  crea ningún commit y el cambio queda solo en disco.
- **Commits acotados por operación.** Cada operación (tarea, borrador,
  documento, decisión, movimiento, archivo o restauración) commitea solo las
  rutas que tocó. El commit se construye sobre un índice temporal que parte de
  HEAD y añade únicamente las entradas de índice de esas rutas, de modo que el
  estado ajeno (ficheros staged, ficheros untracked y entradas de índice de
  terceros) queda intacto antes y después. El commit se crea con
  `commit-tree` y HEAD se mueve con un `update-ref` con comparación
  atómica, que reintenta cuando otro escritor movió HEAD entre medias.
- **Reintentos de staging y guardas de propiedad.** El staging de un fichero
  de tarea se intenta hasta tres veces, con espera de 100 ms y 200 ms entre
  intentos, como el oráculo. Antes de cada intento se comprueba que el hash
  del fichero de trabajo sigue siendo el del inicio de la operación y que las
  entradas de índice son las que la operación dejó: si el fichero cambió
  mientras tanto, la operación se aborta con `Task file changed before it
  could be committed: <ruta>` en lugar de commitear contenido ajeno, y si el
  índice dejó de pertenecer a la operación no se reintenta. El mensaje
  `Git operation 'commit task file <ruta>' failed after 3 attempts: <razón>`
  solo se emite tras tres intentos reales.
- **Recibo y rollback de commit fallido.** Un commit fallido después de
  persistir el cambio se informa como `<cambio>, but committing the change
  failed: <razón>` con salida 1 y deja el efecto en disco. La creación de una
  tarea restaura la entrada de índice solo mientras sigue siendo la que la
  creación stageó y borra el fichero solo si su contenido sigue siendo el
  creado. Si un hook o un proceso ajeno cambió el fichero, lo conserva y falla
  con `Task creation failed, and cleanup could not safely remove the changed
  file at <ruta>...`; si el índice dejó de pertenecer a la operación,
  conserva también el estado staged y lo informa con `Task creation failed,
  and Backlog no longer owned the staged entry...`. El cliente distingue así
  un cambio ya aplicado de uno que nunca ocurrió.
- **Edición de varias tareas.** `task edit <id>...` recorre las tareas una a
  una: cada una se guarda y commitea con su propio mensaje `Update task
  <id>`, los mismos reintentos y hooks, ejecuta su callback de estado y
  reporta `Updated task <id>`. Un fallo por tarea se emite como `Failed to
  update <id>: ...` sin detener las demás y la salida es 1 si hubo algún
  fallo, igual que el oráculo.
- **Hooks.** `pre-commit`, `prepare-commit-msg`, `commit-msg` y
  `post-commit` se ejecutan contra el índice temporal; con
  `bypass_git_hooks: true` se omiten solo `pre-commit` y `commit-msg`,
  como en el oráculo.
- **Callbacks `onStatusChange`.** Se ejecutan después del commit y solo si
  cambió el estado, con el entorno `TASK_ID`, `OLD_STATUS`, `NEW_STATUS` y
  `TASK_TITLE`; el override por tarea (`onStatusChange` en el frontmatter)
  prevalece sobre `on_status_change` de la configuración. Un fallo del callback
  se registra en stderr (`Status change callback failed for <id>: ...`) y no
  bloquea el cambio. La capacidad solo se expone en el perfil local
  confiable: el perfil interno `CallbackProfile::Hosted` falla cerrado sin
  lanzar `sh -c`.
- **IDs compartidos entre worktrees.** La reserva de IDs de tarea escanea los
  ficheros de `tasks`, `archive/tasks` y `completed` de los worktrees
  locales del mismo repositorio, incluidos los anidados bajo el checkout
  principal, y mantiene reservados los IDs archivados. El create lock vive en
  el directorio común de Git, de modo que dos worktrees no asignan el mismo
  ID ni lo reservan dos veces.
- **Carreras y divergencias.** Dos procesos concurrentes sobre el mismo
  repositorio no mezclan efectos: cada uno commitea solo sus rutas, el árbol
  termina limpio y el que pierde la carrera se ve rechazado con un error
  explícito en vez de commitear contenido ajeno.
- **Grabación/replay de `rust-anything` (RA2-01).** La herramienta
  fijada en `compat/locks/rust-anything.lock` (`rust-anything` 5.2.0, commit
  `c77173a8…`, checkout de laboratorio `lab/rust-anything`) graba y reproduce
  los casos PAR-07 con `bun src/cli.ts`: cada caso corre en su propio
  repositorio Git efímero, que `seed.sh` crea antes de la ejecución. El
  recibo versionado en `compat/evidence/hdb-12/app-record-replay.json`
  (`compat/runner/hdb12_record_replay.py`) agrega por caso HEAD, refs, index,
  working tree, hooks y worktrees, clasifica cada caso
  (`PASS`/`FAIL`/`BLOCKED`/`NOT_RUN`/`STALE`), declara su
  `instrument_scope` (`proves`/`does_not_prove`) y registra el digest y la
  revisión embebida del binario candidato contra el que se reproduce. El
  recibo se atribuye por fuente, no por digest: `hdb12_receipt.py` exige que
  la revisión registrada sea un commit limpio alcanzable desde `HEAD`, sin
  cambios fuente entre esa revisión y `HEAD` en `crates`, `compat/runner`,
  `compat/scenarios`, `compat/fixtures`, `Cargo.toml`, `Cargo.lock`,
  `README.md` y `compat/README.md` (`compat/evidence` excluido), y que el
  binario candidato bajo prueba sea limpio de la misma fuente; los SHA-256
  registrado y actual quedan como datos observados.
- **Evidencia.** Escenarios `compat/scenarios/hdb12-*.json` frente al
  oráculo (incluidos `hdb12-commit-failure-changed`, `hdb12-multi-edit` y
  `hdb12-multi-edit-failure`), tests
  `crates/hodei-boards/tests/git_write_integration.rs`, recibo versionado en
  `compat/evidence/hdb-12/receipt.json` generado por
  `compat/runner/hdb12_receipt.py` (9 escenarios y 7 casos auditados, entre
  ellos la carrera entre dos procesos concurrentes, el rollback de creación
  con fichero cambiado y la edición multi-ID contrastados contra el oráculo)
  y recibo versionado de grabación/replay en
  `compat/evidence/hdb-12/app-record-replay.json`.

Límites explícitos: el replay original-contra-original solo caracteriza al
original grabado y no acredita avance Rust; el avance lo aporta el replay
contra el candidato Rust construido de la misma fuente revisada (revisión
limpia alcanzable desde HEAD y sin cambios en las rutas fuente, con el
digest SHA-256 como dato observado y no como igualdad), y el recibo del
instrumento declara qué prueba y qué no en `instrument_scope`; la captura de
archivos regulares de `rust-anything` no
se presenta como prueba de HEAD, refs, index, working tree, hooks ni
worktrees, porque esos efectos se agregan por caso en el canal
`git_effects` del recibo de grabación/replay en una tercera ejecución del
caso; RA2-02 sigue acreditada como
caso auditado (carrera real entre procesos) y no como serie grabada y
reproducida; la ausencia global de conflictos entre ramas o remotos y la
lectura entre ramas pertenecen a PAR-08/HDB-13; las superficies HTTP/MCP/UI/TUI
quedan fuera de este corte; `--help` mantiene el estilo conciso y no replica
la ayuda de commander; la ejecución de hooks usa `git hook run` cuando la
versión de Git lo soporta y recurre al hook heredado cuando no.

## Corte local PAR-19 (2026-12-17)

- **Superficie `doctor`.** `hodei-boards doctor [--fix] [--yes]` diagnostica el
  corpus y repara lo reparable sin perder datos. En modo readonly informa de
  los IDs duplicados, las dependencias sobre sí mismas, los ciclos, los IDs
  duplicados de documentos y decisiones, los borradores que no concuerdan con
  su nombre, los ficheros de tarea archivados fuera de la carpeta de archivo,
  los ficheros ilegibles (UTF-8 inválido) y los prefijos de tarea que chocan
  con un prefijo reservado, sin modificar ningún fichero. Con `--fix --yes`
  renombra solo los duplicados que nombra la vista previa y mueve a la carpeta
  de archivo (creándola si el corpus no la tiene) los ficheros archivados que
  están fuera de ella; el resto del corpus conserva sus bytes. La vista previa
  deja constancia del estado de los ficheros que nombra: si el corpus cambia
  entre la vista previa y la reparación, la reparación no se aplica y se
  informa.
- **Superficie `cleanup`.** `hodei-boards cleanup [--age <días>] [--yes]
  [--dry-run]` archiva las tareas en estado terminal según la edad elegida.
  Sin `--yes` cancela sin archivar nada: una limpieza de rutina nunca vacía el
  tablero.
- **Límites.** No se archiva por rutina, no se reescribe el corpus en bloque y
  no se reparan borradores ni IDs de documento o decisión: sus hallazgos son
  solo diagnóstico. La carpeta de archivo se crea al mover un registro
  archivado que estaba fuera de ella, como hace el upstream. Las referencias
  textuales a un ID duplicado se listan para revisión humana y no se
  reescriben.

## Corte local PAR-13 (2026-12-17)

`hodei-boards browser [--port N] [--host H]` sirve la API local, el bundle del
frontend upstream fijado y sus eventos para el cliente original de Backlog.md:

- **Rutas.** Expone las rutas de operación normal de proyecto (tareas,
  borradores, configuración y estado, workspace en modo single, inicialización
  `POST /api/init`, documentos, decisiones, hitos, búsqueda, `project-file` y
  `GET /assets/*` sobre `backlog/assets`), el bundle React embebido byte a
  byte y el WebSocket de eventos en `GET /ws` y en `/` (el cliente abre la raíz
  en modo single). Las rutas de mantenimiento (`/api/tasks/cleanup`,
  `/api/tasks/duplicates` y `/api/tasks/cleanup/execute`) pertenecen a la
  superficie de reparación (PAR-21) y responden `501` con un error honesto, sin
  fingir un éxito.
- **Autenticación.** No hay: la API local es de un solo usuario y no multiusuario
  autenticada. La confianza se apoya en la guarda de `Host` y `Origin`, que
  rechaza con `403` las autoridades que no resuelven a esta máquina. `--host`
  acepta IP literal o nombre resuelto por el sistema; un nombre irresoluble falla
  con un error explícito.
- **Consistencia.** Las mutaciones usan el mismo núcleo que la CLI (bloqueos por
  identidad, bloqueo de creación con recuperación del obsoleto tras 10 s y
  escritura atómica con preimagen SHA-256), así que una revisión obsoleta o una
  contención de bloqueo responden `409`; las lecturas no se bloquean por un
  create lock retenido y cada mutación emite un único evento.
- **Límites.** El REST finito de lectura se caracteriza con `rust-anything app
  record --http` y replay al candidato (56 casos GET, readiness `GET /api/status`,
  sin ruta health inventada, única normalización de dígitos de versión y corpus
  reubicable mediante marcadores de ruta del laboratorio); el recibo diferencial
  compara cuerpo, estado y tipo de contenido de 78 rutas GET, de 136 peticiones
  de inicialización/assets/mutaciones y de 8 casos de `open-in-editor` contra el
  oráculo, con comparación del árbol de ficheros tras cada mutación (245 casos
  en total, incluidos los auditados); el WebSocket tiene driver Rust propio y el
  frontend upstream se acredita con un smoke Playwright (cargar proyecto,
  crear/editar tarea y observar un cambio externo en vivo). El workspace
  multiproyecto pertenece a PAR-17.

## Corte local PAR-14 (2026-12-17)

`hodei-boards browser` sirve además los recorridos de trabajo de proyecto
del cliente React original fijado (Backlog.md 1.57.4,
`236629be15381f6c3694026854d6e53441b2280c`) conectados a la API local Rust
de PAR-13, conservando rutas, atajos, foco, selección y vuelta atrás:

- **Frontend heredado transitorio.** El bundle de `src/web/` del snapshot
  va embebido en el binario (`crates/hodei-boards/assets/web/`, servido
  por `src/interfaces/web_assets.rs`) con su licencia MIT de Backlog.md y
  el aviso OFL de las fuentes Geist en
  [`assets/web/NOTICE.md`](crates/hodei-boards/assets/web/NOTICE.md). Es
  la interfaz original tal cual: **no es un 100 % Rust** ni una
  reescritura en Rust/WASM; declararlo transitorio es parte de este corte.
- **Avisos del cliente embebido (HDB-277).** El MIT completo de Backlog.md,
  la OFL 1.1 completa de Geist (`assets/web/Geist-OFL.txt`) y los avisos
  transitivos del grafo JS (137 entradas nombre+versión) van embebidos en
  el binario, servidos en `/legal/NOTICE-web.md` y `/legal/Geist-OFL.txt`,
  incluidos en la exportación estática y en la instalación
  (`share/hodei-boards/legal/`) y visibles en Ajustes → About de la GUI.
  El control reproducible
  `python3 scripts/rebuild_web_bundle.py --out-manifest crates/hodei-boards/assets/web/manifest.json`
  (Bun 1.3.13, oráculo `236629be`, parches `0001..0014`) reconstruye el
  bundle desde la fuente fijada y rechaza el resultado si un hash no casa
  o si falta un texto de licencia; es la etapa `web-bundle` del PipelineK
  local.
- **Recorridos acreditados con navegador real.** Lista y tablero con
  arrastrar y soltar, detalle de tarea en panel y en página con
  deeplinks (`/tasks/<id>/<slug>` y `?task=<id>`), edición de criterios,
  guarda de cambios sin guardar con el mismo diálogo, error de
  concurrencia visible («A newer version of this task is available»),
  documentación, decisiones, hitos, borradores, estadísticas, ajustes con
  toggle de tema, diálogo de búsqueda con `Ctrl+K` y preguntas de tarea,
  más los estados vacío y de enlace inválido. La evidencia vive en
  `compat/evidence/hdb-20/` (driver `compat/runner/hdb20_browser_journeys.py`,
  20/20 pasos en Chromium headless contra oráculo y candidato, capturas por
  familia y recibo `receipt.json`); las capturas REST de HDB-16 enlazan
  estos recorridos pero no acreditan la UI (AC7 de HDB-20).
- **Offline.** Sin CDN ni descargas en tiempo de ejecución: el CSS lleva
  las fuentes como `data:` URI y el cliente solo llama a `/api/*` y `/ws`
  del mismo origen. El rebuild offline desde el snapshot reproduce el CSS
  y el favicon byte a byte; el JS difiere solo en la constante de
  plataforma que el build compilado pliega (detalle en el `NOTICE.md`),
  así que el bundle servido es el artefacto del oráculo fijado,
  verificado byte a byte contra `GET /` del oráculo.
- **Límites.** La navegación workspace multiproyecto es PAR-17 y los
  recorridos de mantenimiento (duplicados, reparación y cleanup) son
  PAR-21: sus endpoints siguen respondiendo `501` y no se simulan como
  terminados. La única diferencia visual frente al oráculo en el mismo
  navegador/viewport/tema es el pie con la versión (`v0.1.0` frente a
  `v1.57.4`), clasificada en el recibo.

## Contratos del cliente fijado (HDB-57, 2026-12-19)

La auditoría UX de la GUI fijada dejó tres contratos rotos que el
cliente ya esperaba y que la API local ahora cumple:

- **Readiness en lista y búsqueda.** `GET /api/tasks` incluye por
  tarea `isReady`, `isBlocked` y el objeto `readiness` anidado
  (mismo cálculo y mismo corpus visible —activas más archivadas—
  que el detalle y `eligibility`), y
  `GET /api/search?includeReadiness=true` incluye ese veredicto en
  cada tarea devuelta; sin el parámetro, la búsqueda no cambia. La
  vista Ready del cliente muestra así las tareas desbloqueadas en
  el primer estado y excluye bloqueadas y terminadas.
- **`POST /api/open`.** Responde `200` en proyecto único y dentro
  de `/projects/{id}` en modo workspace (el router anidado lo
  hereda), que es la llamada con la que el cliente monta la vista
  de un proyecto; antes respondía `404` y el Overview no podía
  abrir ningún tablero.
- **Arranque sin proyecto.** `hodei-boards browser` en un
  directorio sin proyecto sirve la GUI en estado no inicializado
  (`/api/status` declara `initialized: false`) y el alta inicial
  desde el asistente (`POST /api/init`) crea un proyecto usable sin
  pasar por la CLI; el resto de errores de apertura (directorio
  inválido, configuración rota) siguen cortando el arranque. Los
  tests de `crates/hodei-boards/tests/api_local.rs` cubren los
  tres contratos.

## Corte local PAR-12 (2026-12-17)

`hodei-boards mcp start` sirve el contrato MCP por `stdin`/`stdout`: JSON-RPC
2.0 con un mensaje por línea, `stdout` reservado al protocolo y cierre por
`stdin`, por `stdout` o por `SIGINT`/`SIGTERM`/`SIGHUP`/`SIGPIPE` con
código `0`. Expone los 31 tools de **proyecto** del snapshot fijado (tareas,
hitos, Definition of Done, documentos y decisiones) y las cuatro guías de
workflow como recursos; `prompts/list` y `resources/templates/list` están
vacíos. La CLI añade `instructions [guide] [--list]` y `agents
--update-instructions`, con las mismas guías y ayuda que el oráculo, y
`--help` lista `mcp`, `instructions` y `agents`.

- Una raíz explícita (`--cwd` o `BACKLOG_CWD`) fija el proyecto; sin ella el
  servidor sigue las raíces que declara el cliente, rechaza raíces múltiples
  con el mensaje del oráculo de forma persistente y se recupera cuando el
  cliente vuelve a declarar una única raíz. Si el cliente no anuncia la
  capacidad `roots`, el servidor permanece en el proyecto de arranque o en
  modo fallback. Sin proyecto inicializado se expone `backlog://init-required`
  con la ruta de arranque entre corchetes (nombre `[launch]`, un único bloque
  `## Debug` y una línea `Resolved directory`), no se anuncian tools y
  `tools/call` responde `Tool not found`.
- Los tools `workspace_*` no se anuncian: pertenecen a PAR-17.
- Los esquemas de `task_create`, `task_edit`, `task_list` y `task_search` se
  generan desde la configuración del proyecto seleccionado y cambian con la
  raíz y con una configuración rota.
- Las mutaciones reutilizan los casos de uso comunes del núcleo, con los
  bloqueos, la escritura atómica de HDB-5 y la validación de dependencias
  (auto-referencia, dependencia inexistente y ciclos) compartida con la CLI.
- Errores de protocolo con el contrato del oráculo (`-32601` método
  desconocido, `-32602` con prefijo `MCP error` para tool, recurso o prompt
  inexistente, `-32603` con el detalle de validación de parámetros), resultados
  de tool con `isError` y `structuredContent.code`, y descarte silencioso de
  mensajes cuyo `params` no es un objeto.
- `notifications/cancelled` suprime la respuesta de la petición cancelada sin
  inutilizar la sesión.
- No hay transporte MCP HTTP: la API local de PAR-13 es REST y no MCP.

Detalle y evidencia: [`compat/README.md`](compat/README.md) y
`compat/evidence/hdb-17/receipt.json` (149 casos diferenciales contra el
oráculo fijado).

## Evidencia de criterios AG-03 (HDB-31)

La evidencia se vincula a cada criterio por el hash SHA-256 de su
texto observado, nunca por su número de presentación: renumerar un
criterio conserva la identidad y su evidencia; editar el texto, aunque
sea un carácter, produce otra identidad y deja la anterior como
historia visible sin reasignar. Los registros viven fuera de los
ficheros de tarea, en `<backlog>/.evidence/<tarea>.json`, y añadirlos
nunca modifica el fichero ni el estado de la tarea: el cierre sigue el
flujo canónico habitual y un `Done` externo se muestra como estado
observado, sin inventar recibos.

Hay cuatro tipos de registro distintos —afirmación, soporte,
evaluación de pertinencia y decisión de aceptación— y cada uno
conserva productor, método, fuente/revisión cuando aplica y clase de
conocimiento (`declared`, `observed`, `derived`, `proposed`). El
estado derivado de un soporte es uno solo entre `verified` (pass
realmente ejecutado aquí, con artefactos que resuelven), `declared`
(declarado), `available` (artefactos disponibles sin ejecución
verificada aquí), `not-available`, `stale`, `not-run`, `blocked` y
`failed`; solo `verified` cumple un criterio. La disponibilidad nunca
se presume por tener una URL. La exportación es portable (identidades
y localizadores, sin autoridad operativa) y al importar se revalida
contra el destino: lo importado nace como mucho `declared`/`available`,
nunca `verified` por la importación. Una aceptación solo se presenta
como confirmada con un recibo de la mutación canónica registrado; sin
él queda `recorded-pending` u `observed-external`.

Comandos: `task evidence list|add|claim|evaluate|accept|export|import`.
`add --run "<comando>"` ejecuta de verdad y registra el código de
salida como conocimiento `observed`; sin `--run` el resultado es
declarado. Las mismas vistas están en MCP (`task_evidence_list`,
`task_evidence_add`, `task_evidence_accept`), en la API local
(`GET|POST /api/tasks/{id}/evidence`) y, en solo lectura y tras la
puerta de visibilidad, en el MCP alojado (`task_evidence_list`); un
principal sin visibilidad sobre la tarea recibe el mismo «no
encontrado» que ante una tarea inexistente. No hay almacén de binarios
(las referencias apuntan, no copian artefactos), ni event-sourcing de
cada byte, ni scoring, ni cierre automático. La retirada de un soporte
por su autoridad dueña se demuestra en SEM-01; aquí se refleja como
estado derivado `not-available`/`stale`.

## Contexto compartido por agentes y personas (HDB-30)

La cápsula de contexto es un DTO versionado y determinista
(`hodei-boards/context-capsule@1`, `crates/hodei-boards-core/src/context.rs`)
que reúne autoridad confiable, identidad HRN, revisiones por fuente,
criterios de aceptación completos y bloqueos decisivos, con omisiones
declaradas. El bloque de autoridad se construye solo desde el perfil y la
política confiables: `handoff.grants` siempre está vacío, `contextOnly` es
`true`, `requiresVerificationBeforeEffect` es `true` y las instrucciones
embebidas en tareas se etiquetan como `untrusted-data` sin modificar los
permisos del handoff. La cápsula es contexto autorizado, nunca una
credencial, un grant ni un claim.

El presupuesto se declara en la unidad y el contador publicados (`bytes` /
`canonical-json-bytes`) y mide el cuerpo de la cápsula (sin omisiones,
presupuesto, procedencia ni checkpoint); el bloque obligatorio nunca se
trunca: si no cabe, se responde `BUDGET_INSUFFICIENT` con el mínimo
aceptado, el contador, las referencias autorizadas y sin contenido oculto.
Los campos opcionales que no caben se listan en `omissions`. El manifiesto
conserva las revisiones por fuente (SHA de Git y revisiones/generaciones
externas) y su digest es procedencia, no un contador único.

Un checkpoint incremental está ligado a cuenta, fuente, tarea e
encarnación: otro ámbito, otro esquema o un checkpoint alterado se rechaza
con `CHECKPOINT_REJECTED`; si es demasiado antiguo se responde una cápsula
completa con `resync` explícito (`checkpoint-too-old`) y sin delta. Un
checkpoint fresco produce un delta que explica criterios modificados,
dependencias cambiadas y evidencia retirada sin mezclar snapshots. Los
recursos distinguen `consulted`, `delivered` y `cited`.

Superficies:

- CLI: `hodei-boards context <id> [--budget N] [--checkpoint file]
  [--save-checkpoint file] [--max-age secs] [--json|--plain]`.
- MCP local: herramienta `task_context_capsule`.
- MCP alojado: `task_context_capsule` sobre la puerta de visibilidad, con
  autoridad alojada y bloqueos ocultos contados de forma anónima.
- API local/alojada: `GET|POST /api/tasks/{id}/context`; en el perfil
  alojado reutiliza la carga filtrada y el confinamiento de evidencia, y una
  tarea no visible responde el mismo `404` que una inexistente.
- TUI: tecla `c` en el detalle abre el panel que renderiza el mismo DTO.

Evidencia: `compat/runner/hdb30_receipt.py` genera
`compat/evidence/hdb-30/receipt.json` (casos puros, integración entre
superficies, MCP alojado y escenarios sobre el binario).

## Revisión y aplicación de cambios propuestos (HDB-34 / AG-04, 2026-12-18)

Las ediciones en lote pueden revisarse antes de aplicarse con un preview
determinista que comparte validación y alcance visibles con la aplicación:
ambos ejecutan el mismo pipeline de edición de tareas (`edit_task`),
con la misma validación de campos y el mismo conjunto visible de tareas.
El preview no adquiere locks, no reserva claims ni escribe el fichero de
tarea; solo registra la propuesta en un sidecar local
`<backlog>/.proposals/` (previews, borradores, operaciones y locks). El
token de preview es opaco (`hdbprev1-<sha256>`), está ligado a tenant,
actor y scope (tenant/actor/scope explícitos en local; cuenta, sujeto
verificado y HRN de la fuente en el perfil alojado), no es transferible
entre tenants, actores o scopes y se revalida antes de cada efecto contra
el claim vigente y la revisión esperada de cada tarea.

Si una tarea cambia entre el preview y la aplicación, la aplicación no
sobrescribe: responde con un recibo rechazado `TASK_CHANGED` y una vista
de conflicto con el contenido original, la propuesta y el estado vigente
observado al releer, preserva localmente el candidato propuesto y permite
rehacer la propuesta contra el estado actual (`redo`), con un token nuevo
ligado al mismo actor; el token anterior no se resucita. El candidato se
conserva también cuando la aplicación falla o no llega la respuesta. Un
conflicto de claim vigente se rechaza como `CLAIM_CHANGED` y un token
presentado por otro actor o tenant falla con
`PREVIEW_TOKEN_NOT_TRANSFERABLE`.

Cada lote devuelve un recibo por elemento con estado explícito
`confirmed`, `rejected`, `failed` o `indeterminate`: solo
`confirmed` lleva identidad de recibo (`rcpt-*`) y revisión resultante;
los contadores nunca anuncian confirmación sin recibo pertinente. No hay
transacción distribuida: cada elemento confirma por separado. Al
reintentar el mismo lote, los confirmados se reutilizan por identidad de
operación (`op-<hash(batch, tarea, revisión esperada)>`) sin repetir el
efecto; una respuesta perdida se reconcilia por esa identidad y la
revisión observada antes de repetir efectos (si el fichero ya contiene la
propuesta se confirma por observación; si divergió un intento previo el
elemento queda indeterminado y no se adivina). La UI Hodei de revisión
(`GET /hodei/changes/{token}` y `GET /hodei/changes.js`, HTML con JS
externo self-hosted y sin `innerHTML`) muestra original, propuesta y
vigente, los conflictos y los botones de releer, rehacer, aplicar y
guardar borrador; solo anuncia confirmación cuando el recibo trae estado
confirmado y revisión resultante. El bundle React upstream fijado no se
modifica.

Superficies: CLI `task change preview|apply|view|redo|draft`, tools MCP
`task_change_preview`, `task_change_apply`, `task_change_view`,
`task_change_draft`, `task_change_redo`, y API local
`POST /api/tasks/changes/preview|apply|draft|redo` y
`GET /api/tasks/changes/{token}`. Las capacidades ampliadas se
identifican como Hodei con `capability:
"hodei-boards/change-proposal@1"` y declaran
`baselineBatchContract: "backlog.md/batch@baseline"`: el contrato batch
original del perfil Backlog (`task edit <ids>`, lotes con éxito parcial)
sigue intacto.

Límites declarados: sin CRDT ni edición simultánea carácter a carácter;
un diff no concede permisos (preview y apply exigen la misma autoridad de
escritura sobre cada tarea; en alojado, un principal de solo lectura no
obtiene preview y sin servicio de claims compuesto las rutas responden
`503` fail-closed, sin fallback al proveedor de fichero); no hay rollback
global de commits entre repositorios; el sidecar `.proposals` se confina
al root canónico en el perfil alojado (un symlink escapado se rechaza y
el destino externo queda intacto).

Evidencia reproducible: `python3 compat/runner/hdb34_receipt.py`
(escribe `compat/evidence/hdb-34/receipt.json` con veredicto por AC y
escenarios CLI end-to-end); detalle en
`compat/evidence/hdb-34/README.md`.

## Planificación por equipos e iteraciones UX-02 (HDB-40, 2026-12-18)

Los equipos pueden alternar Kanban continuo e iteraciones sin imponer
ningún proceso: equipo, tipo de trabajo e iteración son campos
opcionales que viven solo en la extensión portable EXT-01 de la propia
tarea (`hodei.planning`, versión 1), sin segunda entidad editable y sin
registro paralelo de iteraciones:

```yaml
hodei:
  schemaVersion: 1
  planning:
    team: 'core'
    workType: 'bug'
    iteration: '2026-12'
```

El bloque `hodei` es frontmatter desconocido para el formato baseline
Backlog.md, que lo conserva verbatim: el original puede seguir editando
la tarea sin pérdida. Asignar o mover planificación (`plan assign`,
`plan move-iteration`) edita quirúrgicamente solo las líneas de ese
sub-bloque, con el lock por tarea habitual y escritura atómica: no
reescribe `status`, criterios, `updated_date` ni ningún otro campo, y
repetir la misma asignación no cambia ningún byte. Un bloque con
versión no interpretada, no parseable, en estilo flow o con campos
duplicados se rechaza sin escribir. Un proyecto Kanban sin ningún campo
de planificación funciona intacto; armar la primera iteración solo
añade el bloque a las tareas asignadas.

Superficies (mismo motor puro y mismo alcance autorizado que la
experiencia de trabajo UX-01; cambiar de scope no muestra datos del
scope anterior y el trabajo sin iteración nunca es «mi trabajo» en
My Work):

- `hodei-boards plan iteration <nombre>`: trabajo de la iteración
  agrupado por los estados configurados del proyecto (pendiente, y
  completado para el estado terminal configurado; los estados no
  configurados se muestran declarados, ni pendientes ni completados).
- `hodei-boards plan backlog`: todo el trabajo agrupado por iteración
  conocida, con el grupo `unassigned` siempre visible y, separado, el
  trabajo cuya extensión no se interpreta (nunca agrupado como sin
  asignar). Cada vista explica su regla de agrupación y declara los
  datos ausentes (`capacity`, `storyPoints`, `individualProductivity`,
  `velocity`): no se calculan ni estiman métricas inexistentes, y nada
  impone Scrum, puntos ni productividad individual.
- `hodei-boards plan hierarchy <id>`: la jerarquía nativa
  (`parent_task_id` y sus descendientes derivados) separada de las
  dependencias directas y los dependientes; un padre nunca es una
  dependencia ni al revés. Sin árbol paralelo de epics: es el mismo
  vínculo padre-hijo del formato.
- `hodei-boards plan assign <id> --team/--work-type/--iteration`
  (o `--clear-team/--clear-work-type/--clear-iteration`).
- `hodei-boards plan move-iteration <nueva> --task <id>... [--apply]`:
  sin `--apply` solo previsualiza qué cambiaría por tarea; con
  `--apply` aplica por tarea y conserva los conflictos con su motivo
  (completada, fuera del alcance autorizado —respuesta uniforme para
  ausente, retenida o de otro scope—, extensión no interpretada o
  ciclo), sin bloquear ni contaminar a las demás. Reintentar tras
  aplicar es idempotente.
- API local de lectura: `GET /api/work/backlog`,
  `GET /api/work/iteration?iteration=<nombre>` y
  `GET /api/work/hierarchy/{id}`, con los mismos filtros
  (`team`, `workType`, `iteration`, `unassigned`, estado, asignado,
  etiqueta, hito, texto).

Los ciclos relevantes se rechazan con error claro y sin estado parcial:
una vista o jerarquía sobre tareas con padre circular o dependencia
circular falla nombrando el ciclo (las dependencias circulares creadas
por la CLI ya se rechazaban «would create a cycle»). En la operación
masiva, la tarea circular queda en conflicto por tarea.

Límites declarados: el escritor quirúrgico no edita un `planning:` en
estilo flow ni valores con contenido anidado o bloque bajo un campo
tocado (se rechaza y se declara; reescríbalo como mapping por líneas);
la reasignación de padre sigue siendo la del formato (crear con
`--parent` o editar con el original), no se añadió edición de padre en
esta tarea; las vistas leen el corpus activo (las archivadas quedan
fuera, como en My Work); en el perfil alojado las tareas sin bytes de
fichero declaran su planificación ausente en vez de interpretarla; no
hay superficie de planificación en la TUI (CLI y API consumen el mismo
motor puro).

Evidencia reproducible: `python3 compat/runner/hdb40_receipt.py`
(escribe `compat/evidence/hdb-40/receipt.json` con veredicto por AC,
escenarios CLI/API end-to-end e ida/vuelta con el oráculo fijado).

## Cartera y desbloqueos entre proyectos UX-03 (HDB-41, 2026-12-18)

Un responsable puede ver, en una sola lista, los bloqueos y los
resultados desbloqueables entre sus proyectos autorizados sin que
el trabajo se duplique ni se copie. La cartera es una proyección
de lectura sobre las fuentes propietarias: no hay copias
editables en el panel, no hay base de datos de grafos obligatoria
(el índice derivado en memoria basta) y no hay ningún planificador
global que resecuencie trabajo entre proyectos.

La identidad es siempre la clave completa
`cuenta/fuente/proyecto/tarea[@encarnación]`, nunca el id pelado:
dos proyectos que reutilizan el mismo id conservan tareas
distintas en toda la cartera, y un enlace portable global (la
clave canónica, un deep link `boards://` o un id HRN) cruza
únicamente al propietario correcto, con autorización al abrir
como en UX-01: destino inexistente, retenido, de otra fuente o
con otra encarnación responden lo mismo, sin oráculo. Las
dependencias peladas se resuelven solo dentro de su proyecto;
las referencias globales nombran a su fuente dueña y se resuelven
solo contra ella, reutilizando la semántica de readiness nativa
y los campos `hodei.planning` de UX-02 cuando clasifican.

Los bloqueos transitivos son un conjunto por clave: un
descendiente compartido, alcanzable por varios caminos o por
varios proyectos, se cuenta una vez (en cada entrada y en el
total de bloqueantes únicos), y la cartera enumera qué se
desbloquearía completando cada bloqueante único restante. En un
ciclo de dependencias (o una auto-dependencia) la tarea sigue
bloqueada, pero nunca es su propio bloqueante: no aparece en su
lista transitiva ni se cuenta a sí misma, y ningún par del ciclo
es desbloqueable completando al otro. Lo que
no se puede conocer nunca cuenta como resuelto: una dependencia
ausente, retenida o en una fuente caída o desactualizada se
muestra como desconocida (`unknown` / `blocked-unknown`, nunca
lista ni desbloqueada). La caída o la antigüedad de una fuente se
reflejan como cobertura parcial con la revisión efectivamente
servida (SHA de Git o generación del proveedor, distintos como
en la federación HST-04), manteniendo útiles los resultados de
las demás fuentes; recrear el índice rederiva todo desde las
fuentes y no altera ningún fichero de tarea. Dos precisiones de
honestidad de cobertura: si el árbol servido difiere de HEAD en
la ruta de la fuente (contenido sin commitear), las tareas se
sirven pero la cobertura es parcial y la revisión se declara
HEAD con la marca `dirty` (nunca el SHA a secas como revisión
del contenido nuevo); y un corpus ilegible (por ejemplo,
`backlog/tasks` sustituido por un fichero) degrada la fuente a
`unavailable` con `failedSources` >= 1 conservando HEAD, nunca
una vista completa silenciosa con cero elementos. La antigüedad
también es real en la CLI: las fuentes se observan al cargar y
`--now` fija el instante de la vista, así que una edad mayor
que `--max-age` declara la fuente `stale` de verdad. Editar desde la
cartera pasa por el mismo servicio de edición de la fuente
propietaria (escritura confirmada con revisión esperada) y
devuelve su recibo y su revisión resultante; no hay mutación
silenciosa ni estado paralelo propio. Los datos se consultan por
CLI y por API con el mismo motor puro y la misma autorización
por fuente, así que ambos dan el mismo resultado autorizado para
el mismo principal.

Superficies:

- `hodei-boards portfolio list [--source <ruta>]...`: lista o
  tabla de la cartera multiproyecto con bloqueos, desconocidos,
  conteos sin duplicar y cobertura por fuente. Sin `--source`,
  el proyecto actual es la única fuente.
- `hodei-boards portfolio open <enlace-portable>`: autoriza y
  abre la tarea en el momento de abrirla y responde no-encontrado
  uniforme ante cualquier destino no visible.
- `hodei-boards portfolio edit <enlace-portable> [--title|--status]
  [--expected-revision <sha256>]`: edita solo a través del
  servicio de la fuente propietaria y devuelve su recibo/revisión.
- `hodei-boards portfolio rebuild`: recrea el índice derivado
  desde las fuentes canónicas sin tocar ningún byte.
- API local: `GET /api/work/portfolio` (la misma vista, con los
  filtros de trabajo de UX-02) y `POST /api/work/portfolio/edit`
  en el perfil local; en el perfil alojado la edición sigue
  siendo la ruta de federación por fuente propietaria.

Límites declarados: las vistas leen el corpus activo de cada
fuente (las tareas archivadas quedan fuera, como en UX-01/UX-02);
la superficie multiproyecto es la CLI, mientras que la API local
sirve el proyecto abierto como su única fuente (en alojado, el
corpus visible del principal tras la puerta de autorización); no
hay superficie de cartera en la TUI (CLI y API consumen el mismo
motor puro); no se ofrece ningún grafo interactivo, solo la lista
con sus bloqueantes y desbloqueos derivados de los mismos datos.

Evidencia reproducible: `python3 compat/runner/hdb41_receipt.py`
(escribe `compat/evidence/hdb-41/receipt.json` con veredicto por
AC y escenarios multiproyecto end-to-end).

## Expediente del trabajo e intervenciones UX-04 (HDB-42, 2026-12-18)

Una persona abre el expediente de una tarea y ve tres planos
distintos, cada uno con su fuente y su revisión, sin que el
expediente duplique el estado de ninguno: (a) el estado nativo
del trabajo, la tarea tal cual está escrita; (b) la ejecución y
coordinación observadas —solicitudes, recibos y claim— como
referencias observadas, nunca como estado propio; y (c) la
evidencia y la aceptación por criterio, con el informe AG-03
reutilizado tal cual. Un `Done` externo sigue visible como
`Done` aunque falte un recibo de aceptación: no se inventa
ninguna aprobación y la tarea no se reabre automáticamente.
Por criterio se muestra el candidato (el resultado de ejecución
aún vigente y/o el soporte más reciente, explícitamente
distintos), la evidencia pertinente, la explicación de las
carencias con su próxima comprobación y las decisiones de
revisión (evaluaciones y aceptaciones) de esa identidad.
Modificar o renumerar un criterio conserva su historial: la
renumeración mantiene la identidad y el cumplimiento, y la
edición deja la evidencia anterior como historial de su propio
hash, sin acreditar automáticamente el texto nuevo.

La cronología proyecta cambios y resultados materiales desde
las fuentes (revisión de la tarea, registros de evidencia,
solicitud y recibos de ejecución, preguntas y decisiones del
proyecto), una proyección de lectura sin almacén nuevo. La
bandeja de intervenciones lleva cada causa material —conflicto,
evidencia pendiente u obsoleta, resultado indeterminado,
pregunta abierta— a su próxima acción dentro del flujo de
resolución existente (evidencia, ejecución/reconciliación,
claim o preguntas), conservando la causa. La identidad de cada
entrada digiere causa, referencia y revisión observada, así que
la misma causa sobre la misma revisión no duplica entradas al
reconstruir el expediente; una espera normal o una
recomendación no crean aprobación obligatoria ni otra tarea.

Los controles aparecen solo si el adaptador y los permisos los
ofrecen de verdad en esta base: orientar sobre la cápsula
compartida, registrar una solicitud, entregar y reconciliar
existen en el ejecutor de referencia INT-01, y cada ejecución
distingue solicitud registrada, acuse y estado observado.
Pausar, cancelar o adoptar no existen en ese adaptador y se
declaran no disponibles: una pausa pedida o una lease vencida
nunca se presenta como proceso detenido, y un resultado
desconocido no se reintenta a ciegas —bloquea entrega y
reintento hasta reconciliar por lookup, como dice la propia
intervención—. El relevo conserva desde el checkpoint de la
cápsula y los recibos existentes el candidato, las operaciones
pendientes, la evidencia que cumple y la próxima comprobación;
la UI reconcilia antes de un sucesor o un nuevo intento, y
cambiar de sesión no crea otra reserva ni reejecuta trabajo.
Los enlaces, la cronología y las intervenciones respetan los
permisos al abrirse (sin oráculo entre scopes, como en UX-01) y
la bandeja es una lista ordenada consumible por la lista de
foco/teclado de UX-01; bajo el mismo contexto autorizado, la
cápsula AG-02 va verbatim —la misma que consume MCP— sin
resumen editorial independiente.

Superficies:

- `hodei-boards dossier <id> [--request <id>]... [--now <ts>]`: el
  expediente en texto plano o `--json` (los tres planos, criterios,
  cronología, intervenciones, controles, relevo y cápsula).
- API local: `GET /api/work/tasks/{id}/dossier` (la misma vista;
  `?request=id1,id2` nombra ejecuciones concretas). En el perfil
  alojado compone nativo, cápsula, evidencia y claim lavado, y
  declara ejecuciones y decisiones como desconocidas por no
  componer esos proveedores tras la puerta.

Límites declarados: el journal INT-01 no ofrece un listado por
tarea, así que las ejecuciones observadas son los ids nombrados
con `--request`, los deterministas de los criterios actuales ya
emitidos y los pendientes del outbox de la tarea; una entrega de
una revisión superada solo entra si se nombra explícitamente. No
hay herramienta MCP nueva ni superficie de expediente en la TUI:
CLI y API consumen el mismo motor puro y la cápsula compartida
con MCP viaja verbatim. Pausa, cancelación y adopción no existen
en el adaptador de referencia y no se simulan; sin Factory ni
Fabric real el expediente funciona con INT-01, como pide el
límite literal de la tarea. Abrir el expediente abre el journal
SQLite local (puede crear `.hodei-boards/operational-state` si
no existe, como la superficie de estado de ejecución) pero no
escribe ningún byte de tarea ni registro nuevo.

Evidencia reproducible: `python3 compat/runner/hdb42_receipt.py`
(escribe `compat/evidence/hdb-42/receipt.json` con veredicto por
AC, escenarios CLI/API end-to-end y suites de regresión).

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
cargo test --offline -p hodei-boards --test task_mutations
cargo test --offline -p hodei-boards --test doc_mutations
cargo test --offline -p hodei-boards --test task_lifecycle
cargo test --offline -p hodei-boards --test decisions_questions
python3 compat/runner/hdb9_receipt.py --candidate-bin <bin>
python3 compat/runner/hdb10_receipt.py --candidate-bin <bin>
python3 compat/runner/hdb34_receipt.py
python3 compat/runner/check_lock_interop.py
python3 compat/runner/check_par03_roundtrip.py --candidate-bin <bin>
python3 compat/runner/check_hdb6_scenarios.py --candidate-bin <bin>
python3 compat/runner/check_hdb6_roundtrip.py --candidate-bin <bin>
python3 compat/runner/check_hdb6_app.py --candidate-bin <bin>
python3 compat/runner/check_workspace_tests.py --output compat/evidence/hdb-6/workspace-tests.json
python3 compat/runner/hdb7_receipt.py --candidate-bin <bin>
python3 compat/runner/check_hdb7_roundtrip.py --candidate-bin <bin>
python3 compat/runner/check_document_lock_interop.py
python3 compat/runner/check_workspace_tests.py
```

Los escenarios PAR-03 se ejecutan con el mismo runner; el escenario
`par03-raw-observer-divergence` produce un `FAIL` intencional únicamente en
el canal `raw_files`, que demuestra la divergencia de integridad que el
comparador de texto ordinario no observa.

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
| `hodei-boards-fs` | Primitivas atómicas de fichero Linux (`renameat2`) aisladas del resto del workspace |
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

## Compatibilidad con Backlog.md 2.x (HDB-376)

El port declara su contrato frente a Backlog.md 2.x en
[`docs/compatibilidad-backlog-md-2x.md`](docs/compatibilidad-backlog-md-2x.md)
y en la matriz ejecutable `compat/parity/backlog-md-2x.json`: fixtures 2.x y
migrados versionados en `compat/fixtures/hdb376-*` con su procedencia, recibo
`compat/runner/hdb376_receipt.py` y evidencia en
`compat/evidence/hdb-376/receipt.json`. Cubre lectura y edición preservadora
de tareas, decisiones promovidas, etiquetas, hitos, documentos y
configuración; round-trip de la migración de categorías a etiquetas y de la
disposición multiproyecto (`projects` como mounts en solo lectura); Groma
preservado sin ser autoridad; el servidor MCP propio como extensión Hodei; y
export/import XDG solo por API explícita. El `projects` de 1.57.4 sigue
leyéndose como categorías y nunca se reinterpreta como mounts. Las
divergencias (nombres de fichero sin prefijo de ID, `completed/`, `labels`
en documentos, orden de claves desconocidas, ausencia de auto-upgrade, MCP
retirado en 2.x, esquema JSON v2 no reclamado) y los `NOT_RUN` (vistas y
servidor Groma, diferencial sin `--oracle-2x-bin`, CLI de import/export XDG)
están declarados en la matriz y en la documentación.

## Licencia

MIT — véase [`LICENSE`](LICENSE). El upstream Backlog.md también es MIT;
sus avisos se conservan con cualquier código que se porte.
