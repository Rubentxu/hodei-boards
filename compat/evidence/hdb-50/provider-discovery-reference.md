# Referencia: descubrimiento progresivo de proveedor y capacidades

Texto de referencia para incorporar tal cual a las referencias de las skills
que componen proveedores Backlog.md (por ejemplo `backlog-agile-workflow` y
`delegated-task-loop`). Es una referencia consultable, no una fase ni un paso
obligatorio nuevo: no impone procedimiento y no cambia la autoridad de ningún
recorrido existente. La autoridad de cada tarea sigue siendo su fichero
Markdown en `backlog/tasks/`; el bloque `hodei:` de su cabecera es un dato
más, nunca la fuente de verdad del estado convencional.

## Cómo se descubre el proveedor

- **MCP `initialize` no distingue al proveedor.** Ambos proveedores (el
  convencional Backlog.md y Hodei Boards) responden con la misma identidad de
  compatibilidad: protocolo `2025-06-18`, `serverInfo` `backlog.md 1.57.4` y
  las mismas capacidades e instrucciones. No uses `serverInfo` para decidir
  qué proveedor es.
- **La superficie anunciada sí distingue.** En `tools/list`, el proveedor
  convencional anuncia 31 herramientas y Hodei Boards anuncia 45: las mismas
  31 entradas, en el mismo orden, más 14 extensiones (ver abajo). El conjunto
  anunciado en la sesión actual es la única lista de la que puede partir
  cualquier invocación.
- **La CLI sí se identifica.** `--version` del convencional es `1.57.4`; la de
  Hodei Boards es `hodei-boards 0.1.0 (revision <sha>[-dirty], profile
  <perfil>)`. En `--help`, solo Hodei Boards muestra su superficie de
  extensión (por ejemplo `extension export`).
- **Sin proyecto no hay herramientas.** Fuera de un proyecto inicializado,
  ambos proveedores anuncian `tools/list` vacío y el recurso
  `backlog://init-required` en su lugar. Eso significa «nada que invocar
  todavía», no un error del recorrido.
- **El estado de la extensión es por tarea.** La CLI `extension export`
  (solo Hodei Boards) declara, sin tocar el fichero: `absent` con identidad
  `ambiguous` si la tarea no tiene bloque `hodei:`; `unknown-version-preserved`
  si el bloque existe con una versión no reconocida; y con identidad
  `resolved` y clave de alcance de evidencia si el bloque es válido.

## Regla de uso: extensión solo si anunciada

Una herramienta de extensión solo se invoca si apareció en el `tools/list`
de la sesión actual con ese proveedor. Si no está anunciada, no se invoca:
ni siquiera para comprobar si existe. El trabajo continúa con las
herramientas convencionales anunciadas, que bastan para el recorrido
completo. Si se reconecta a otro proveedor o se abre otra sesión, la
capacidad se vuelve a descubrir; lo anunciado en una sesión no se presupone
en otra.

## Fallback convencional y ausencia

- Crear, consultar, editar y cerrar tareas con criterios funciona igual sin
  bloque `hodei:` y sin ninguna extensión anunciada. La ausencia de extensión
  no bloquea el recorrido ni cambia la autoridad: el fichero convencional es
  la tarea.
- En un entorno con solo el proveedor convencional, el recorrido completo se
  hace sin nada de Boards: ninguna extensión está anunciada y ninguna se
  necesita.
- Exportar una tarea sin bloque declara `absent` y es de solo lectura: el
  fichero queda byte a byte intacto.

## Capacidad parcial

- **Versión de extensión desconocida:** el bloque se preserva tal cual en el
  fichero y se redacta al exportarlo; nunca se interpreta como autoridad
  (una ACL o unas claims dentro de un bloque de versión desconocida no
  conceden nada). Las ediciones convencionales siguen funcionando y dejan el
  bloque verbatim.
- **Bloque válido:** una edición convencional (estado, criterios, resumen)
  lo conserva; la identidad de la extensión no se reescribe por editar lo
  convencional.
- **Subconjunto anunciado:** si un proveedor anuncia solo parte de las
  extensiones, se usan únicamente las anunciadas y el resto degrada al
  flujo convencional, sin cambiar la autoridad ni tocar el fichero por el
  mero hecho de degradar.
- **Ningún proveedor utilizable:** si `tools/list` viene vacío, no se invoca
  nada y se informa de que falta inicializar el proyecto
  (`backlog://init-required`); no se inventa una superficie.

## Capacidades extendidas reales hoy (opcionales, solo si anunciadas)

Extensiones MCP de Hodei Boards (14, sobre las 31 convencionales):
`task_explain_eligibility`, `task_claim`, `task_renew`, `task_release`
(claims y elegibilidad), `task_context_capsule` (cápsulas de contexto),
`task_evidence_list`, `task_evidence_add`, `task_evidence_accept`
(evidencia), `task_semantic_explain` y `task_change_preview`,
`task_change_apply`, `task_change_view`, `task_change_draft`,
`task_change_redo` (propuestas de cambio).

Superficies CLI opcionales de Hodei Boards sin equivalente MCP anunciado:
recibos de ejecución (`task execution …`), dossier de tarea (`dossier
<id>`), y las formas CLI de claims, evidencia, cápsula y `extension
export|import`. Son capacidades del binario Boards: existen solo con ese
proveedor y ningún recorrido convencional depende de ellas.
