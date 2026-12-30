# HDB-313 — Conectar la cartera y el tablero conjunto (R9-06)

Evidencia de la entrega Studio de la cartera multiproyecto, el tablero
conjunto y el alta de proyecto sobre el binario Rust, con el arnés
[`compat/runner/hdb313_receipt.py`](../../runner/hdb313_receipt.py)
(derivado de HDB-312). Sin push, sin merge y sin cierre de la tarea:
la revisión independiente decide sobre las excepciones.

## Veredictos separados

- **Integridad del arnés: PASS.** Referencias del kit verificadas por
  SHA-256 (138), semilla/CLI sin discrepancias en ambas corridas
  (16 tareas cotejadas, 0 mismatches), determinismo run1/run2 en los
  9 casos (Δ % = 0,0), aislamiento del backlog del usuario y del
  árbol (sin cambios fuera de `evidence/` y del propio arnés),
  `--verify` y `--self-test` en verde. Salida de la corrida final:

  ```text
  HDB313 visual portfolio 1440x900: DIFERENCIA pct=1.933 edge_max=0.0 flat_max=0
  HDB313 visual multi 1440x900: DIFERENCIA pct=4.339 edge_max=2.3 flat_max=0
  HDB313 visual alta 1440x900: REQUIERE_REVISION pct=0.875 edge_max=0.0 flat_max=0
  HDB313 visual portfolio 1280x720: DIFERENCIA pct=1.92 edge_max=0.0 flat_max=0
  HDB313 visual multi 1280x720: DIFERENCIA pct=4.684 edge_max=2.3 flat_max=0
  HDB313 visual alta 1280x720: DIFERENCIA pct=1.094 edge_max=0.0 flat_max=0
  HDB313 visual portfolio 390x844: DIFERENCIA pct=5.198 edge_max=1.48 flat_max=0
  HDB313 visual multi 390x844: DIFERENCIA pct=4.158 edge_max=2.3 flat_max=0
  HDB313 visual alta 390x844: DIFERENCIA pct=1.266 edge_max=0.0 flat_max=0
  HDB313 product verdict: FAIL (...)
  HDB313 harness integrity: PASS failures=[]
  ```

- **Producto: FAIL numérico en `portfolio` y `multi`; `alta` solo
  excede el 1 % en 1280×720 (1,094 %) y 390×844 (1,266 %).** Bordes
  DOM dentro de tolerancia en los 9 casos (máx. 2,3 px frente a
  4 px de escritorio y 6 px en móvil) y planos a 0 en los 9 casos.
  El exceso es texto y datos de laboratorio frente a la semilla
  (descompuesto abajo), no geometría: cabeceras a 0 px en todos los
  casos. Veredicto de producto en el recibo: `FAIL`, pendiente de la
  revisión independiente como excepción justificada por dato.

## Superficie entregada

Parche `0045` sobre la serie `0001..0044`, bundle reconstruido con
`all_match: true` (45 parches; focal persistido en
`capability-traversal.txt`: `capability_traversal` 9/9 con el conteo
actualizado a 45 en `crates/hodei-boards/tests/capability_traversal.rs`):

- Rust: `GET /api/workspace` relee el manifiesto en cada petición y
  añade por proyecto `served`, `taskPrefix`, `statusCounts` y
  `branch`; nuevo `POST /api/workspace/projects` (alta de raíz
  autorizada) que solo acepta rutas canónicas dentro de la raíz del
  workspace, rechaza duplicados de ruta/id/prefijo con 409 sin
  escribir, rechaza fuera de ámbito con 403 y reescribe el manifiesto
  de forma atómica (temporal + rename). En modo hosted el alta exige
  la acción de escritura de fuente (`ACTION_WRITE_SOURCE`).
- `StudioPortfolio.tsx`: con la navegación Studio, la raíz del
  workspace es la cartera — tarjetas por proyecto (prefijo en
  píldora, nombre, repositorio y rama reales, barra de progreso con
  «N de M hechas», distintivos Git/Boards derivados de la rama y de
  las tareas abiertas, Abrir/Ajustes reales y Entrega informativa),
  secciones de dependencias entre proyectos y repositorios con datos
  reales, cajón «Añadir proyecto» del prototipo (540 px) que guarda
  contra el endpoint anterior, y tablero multiproyecto con las
  tareas de los proyectos servidos, clave completa visible
  (HOD-101…) en cada tarjeta, píldora de motivo (espera por
  dependencia o falta de respuesta) derivada de los datos y apertura
  de la tarea en su proyecto. Cableado en `WorkspacePage` solo con
  Studio activo; el overview clásico queda intacto.
- `studio-portfolio.css`: rejilla de tarjetas (3 columnas, 1 en
  móvil), pista de progreso, botones-enlace y altura del textarea de
  definición de terminado (90 px como el prototipo).

## Regiones entregadas y medidas (AC4/AC5)

- `portfolio`: el rect `#workspace` del prototipo recortado por
  debajo de las tarjetas (cabecera, resumen y tarjetas). Las
  secciones de dependencias/repositorios quedan fuera de la región.
- `multi`: el mismo rect `#workspace` completo del tablero conjunto.
- `alta`: el panel lateral (`x=[W-540,W)` en escritorio; viewport
  completo en móvil), como en HDB-312. La superficie atenuada no
  entra.

| Caso | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| portfolio | 1,933 % DIFERENCIA | 1,920 % DIFERENCIA | 5,198 % DIFERENCIA |
| multi | 4,339 % DIFERENCIA | 4,684 % DIFERENCIA | 4,158 % DIFERENCIA |
| alta | 0,875 % REQUIERE | 1,094 % DIFERENCIA | 1,266 % DIFERENCIA |

Bordes DOM: Δ máx. 0,0 px en `portfolio`/`alta` de escritorio,
1,48 px en `portfolio` móvil y 2,3 px en `multi` (cabeceras de
carril) en los tres tamaños. Planos: Δ máx. 0 en los 9 casos. Sin
controles interactivos ausentes en las regiones (inventario en el
recibo: `absent_interactive_controls` vacío en los 9 casos).

Descomposición por slices con unión candidato/prototipo
(run1 = run2). El último grupo de cada estado, `resto_region`,
cubre el rect completo de la región **por construcción**, así que
el resto no atribuido es 0 por construcción y no una medición
independiente: el residuo medido es el conteo del propio grupo
`resto_region` (fondo y huecos fuera de todo rect de elemento), y
la suma de grupos cuadra con el total de la región:

- `portfolio` 1440: cabecera 0, resumen 1660 ("Entregas locales"
  frente a «Entregas simuladas»), y dentro de las tarjetas los
  sub-slices medidos con rects del prototipo: linea_repo 1873
  («project-hod/pk/nd · sin rama» frente a
  «Rubentxu/hodei-boards · main»), pildora_git 759 («Git · Sin
  rama» frente a «Integrado»), hueco_iteracion 456 (el texto
  «Ciclo 12» del prototipo sin equivalente candidato) y el resto
  de cada tarjeta (HOD 1216, PK 618, ND 1624). Suma: 8206 px =
  1,933 % de la región. A 1280×720: cabecera 1, resumen 1660,
  linea_repo 1873, pildora_git 759, hueco_iteracion 456,
  tarjetas 1120/618/1468. En móvil (390×844): resumen 2130,
  linea_repo 2134, pildora_git 949, hueco_iteracion 456,
  tarjetas 3919/2969/2547; total 5,198 %.
- `multi` 1440: cabecera 0, pestañas 1068 ("Flujo" deshabilitado
  nombrado), resumen 11, lane_heads 609 (solo el primer rect de
  cabecera; ver excepción), hod101_hod102_cards 7423,
  hod104_zone 3715, hod105_card 3440, hod106_card 4367 y
  `other_cards` **por tarjeta**: HOD-103 4144, HOD-104.1 3436,
  HOD-107 3296, HOD-108 3023, HOD-109 3071, ND-102 1906,
  PK-101 2792, y ND-101/PK-102/HOD-116 a 0 (bajo el pliegue en
  ambos lados); resto_region 1658 (huecos y fondo; el último
  grupo cubre la región por construcción). A 1280×720:
  hod101_hod102 7405, hod104_zone 3729, hod105 3437, hod106 3179,
  other por tarjeta HOD-103 2608, HOD-107 3301, HOD-108 3011,
  HOD-109 2319 (HOD-104.1/ND-102/PK-101 a 0 en región). A
  390×844: hod101_hod102 7259 y other solo HOD-103 2777, con
  hod104_zone/hod105/hod106 a 0 en región.
  Δ medidos contra HDB-312 `lote` (misma semilla y rasterizador):
  a 1440, lane_heads −258, hod101_hod102 +6400, hod104_zone
  +2010, hod105 −540, hod106 −80, other_cards +21555;
  a 1280, lane_heads −258, hod101_hod102 +6382, hod104_zone
  +2124, hod105 −346, hod106 +380, other_cards +11239;
  a 390, lane_heads +289, hod101_hod102 +6236, hod104/hod105/
  hod106 0, other_cards +2777. El Δ de lane_heads **no** es
  comparable en definición (312 midió las tres cabeceras; 313,
  solo la primera) y no se interpreta.
- `alta` 1440: cabecera 0, nombre/prefijo/repo 0, equipo 330 e
  iteración 144 (interior de controles nativos; el mismo
  rasterizador mide 816 px constantes dentro del panel en los tres
  tamaños contra el kit), definición 2440 (el textarea mide los
  mismos 90 px que el prototipo y lleva las mismas dos líneas: el
  residuo es el render interior del control y el aviso recortado a
  dos líneas), acciones
  0 y resto_region 1340. En 1280×720 y 390×844 el total (1,094 % y
  1,266 %) repite los mismos slices; el exceso sobre el 1 % es el
  denominador menor de la región, no un defecto nuevo.

El rasterizador local reproduce el kit al 0,000 % en
`portfolio`/`multi` y con 816 px constantes en `alta`
(`visual.same_rasterizer_kit_vs_local`): es diferencia de render del
prototipo, no del candidato.

## Recorridos (reales, con relectura CLI tras cada escritura)

Los siete en PASS, con la salida CLI/API persistida en el recibo:

1. `multi_claves_y_apertura`: el tablero conjunto lista las 14
   tareas de la semilla; HOD-101, PK-101 y ND-101 se ven con su
   clave completa; abrir HOD-101 desde el conjunto llega a la ficha
   en el ámbito hod (URL con HOD-101, clave visible en la página) y
   el título coteja con `task view HOD-101 --json`.
2. `alternar_tres_homonimas` (AC2): se crean por CLI tres tareas con
   el mismo título (HOD-116, PK-103, ND-103). Desde la cartera se
   abre cada proyecto con «Abrir» (la cabecera nombra el proyecto),
   se abre la homónima en cada ámbito (título de ficha, URL y clave
   completa visibles) y por CLI (`task view --json` en cada
   directorio) id, título y estado coinciden. El selector de
   proyecto del rail devuelve el tablero a hod.
3. `alta_raiz_desde_ui_y_reinicio` (AC2): un cuarto proyecto
   (LAB/LAB-1) creado por CLI bajo la raíz del workspace se da de
   alta desde el cajón de la UI; la cartera lo lista al instante con
   el aviso de reinicio (`served: false` en la API) y el manifiesto
   ya contiene `lab:`. Tras reiniciar el servidor sobre la misma
   copia, la tarjeta sigue visible, `served: true`, «Abrir» lleva
   al tablero de lab y la CLI relee LAB-1.
4. `alta_duplicada_rechazada` (AC3): repetir el alta de la misma
   raíz muestra `PROJECT_DUPLICATE_PATH`, el cajón permanece abierto
   y ni el manifiesto (SHA-256 idéntico) ni el número de proyectos
   del listado cambian.
5. `raiz_inaccesible_no_oculta_las_demas` (AC3): renombrada la
   carpeta de PK con el servidor en marcha, su tarjeta muestra el
   error (`lstat …/project-pk`) con las demás visibles y abribles
   (ND abre su tablero; la CLI de HOD sigue leyendo HOD-101); al
   restaurar el nombre, la cartera vuelve a la normalidad.
6. `ruta_fuera_de_ambito_sin_mezclar` (AC3): un proyecto EVL creado
   por CLI fuera de la raíz del workspace se rechaza en la UI con
   `PROJECT_OUT_OF_SCOPE`; su id no existe en el listado y su tarea
   no aparece en el tablero conjunto. La búsqueda se ejercita de
   verdad: en el tablero de HOD se abre el panel de búsqueda
   (Ctrl+K no respondió sobre esa página en este arnés y se abrió
   con el botón de la cabecera, `search_opened_via` en el recibo),
   se teclea «Fuera de ambito R906EVL» en `global-search-input` y
   las opciones resultantes (0) no contienen el título ni la clave
   EVL-1. La CLI confirma que la tarea EVL-1 existe solo en su
   directorio.
7. `fallback_clasico`: con la preferencia Studio desactivada no hay
   cartera Studio y el overview clásico («Overview») sigue en pie.

Negativos API directos (persistidos): duplicado → 409
`PROJECT_DUPLICATE_PATH`; fuera de ámbito → 403
`PROJECT_OUT_OF_SCOPE`; sin `path` → 400 `PROJECT_INVALID`; ruta
inexistente dentro de la raíz → 422 `PROJECT_NOT_FOUND`; tras el
reinicio el listado marca `lab` servido y `evl` ausente.
Seguridad del ámbito (canonicalize + prefijo por componentes,
ejercitado, no presupuesto): traversal a ruta inexistente fuera
(`<raíz>/../fuera-r9-06`) → 422 `PROJECT_NOT_FOUND`; traversal al
proyecto EVL existente (`<raíz>/../outside/project-evil`) → 403
`PROJECT_OUT_OF_SCOPE`; symlink dentro de la raíz que apunta a EVL
→ 403; la raíz del workspace en sí → 403; ruta relativa
`../outside/project-evil` (resuelta contra el cwd del servidor) →
403; ruta relativa `project-hod` → 409 duplicada. El SHA-256 del
manifiesto es idéntico antes y después de los seis intentos
(`manifest_unchanged: true` en el recibo): ningún negativo escribió.

Este arnés **no usa MCP**: cada campo afirmado se leyó de la CLI
(`task view --json`, cuyos campos cuelgan del objeto `task` de la
respuesta) o de la API local del servidor Rust. La «clave completa»
se aserta como proyecto/número visible en la tarjeta (multi), en la
URL de la ficha y en el cuerpo, y cotejada por CLI; no solo el
título corto.

## Excepciones propuestas para revisión independiente

1. **Regiones**: `portfolio` termina bajo las tarjetas; las
   secciones de dependencias y repositorios se renderizan con datos
   reales pero no se comparan. `multi` sí incluye todo el contenido
   visible del tablero conjunto.
2. **Dato frente a laboratorio (cartera)**: repositorio y rama
   reales (carpeta `project-*`, init `--no-git` sin rama) frente a
   «Rubentxu/… · main»; «Git · Sin rama» donde el prototipo dice
   «Integrado»; la iteración «Ciclo 12» no existe como campo del
   proyecto en Rust y la tarjeta no la muestra. En proyectos
   nuevos esa ausencia es en parte autoinducida: el cajón recoge
   la iteración activa y el servidor la descarta, ya anunciado en
   el aviso del propio cajón. Los sub-slices
   linea_repo/pildora_git/hueco_iteracion miden esa parte por
   separado en los tres tamaños (1440: 1873/759/456 px). Es el
   grueso de los slices de tarjeta y del resumen
   («Entregas locales», honesto, frente a «simuladas»).
3. **«Multi» medido contra HDB-312, no heredado por analogía
   (causa: dato + tarjeta simplificada)**: Δ por grupo contra
   `lote` de HDB-312 en la tabla de slices (hod101_hod102
   +6400/+6382/+6236 px a 1440/1280/390; other_cards
   +21555/+11239/+2777). `lane_heads` difiere en definición
   (312: tres cabeceras; 313: solo el primer rect) y su Δ no se
   interpreta. `other_cards` va acotado por tarjeta en el recibo
   (1440: HOD-103 4144, HOD-104.1 3436, HOD-107 3296, HOD-108 3023,
   HOD-109 3071, PK-101 2792, ND-102 1906; ND-101/PK-102/HOD-116
   a 0 bajo el pliegue). Atribución solo de lo medido: faltan las
   píldoras «Espera a ND-101» (HOD-101) y «Espera a PK-101»
   (HOD-102) por dependencias entre proyectos NOT_IMPORTED; falta
   la píldora «Revisión» de HOD-104 por propuesta no importada;
   HOD-104.1 es una tarjeta solo-candidata dentro de la región
   (la HOD-116 del prototipo queda bajo el pliegue). El resto por
   tarjeta —por ejemplo HOD-103/107/108/109 y PK-101, cuyo
   contenido visible coincide en la captura— queda como residual
   declarado **sin causa atribuida**: deriva de render de la
   tarjeta multiproyecto simplificada frente a la tarjeta de
   tablero de HDB-311/312, no de las dependencias.
4. **Alta**: equipo, iteración activa y definición de terminado
   viajan en el formulario pero el servidor solo registra raíz,
   nombre y prefijo (el aviso del cajón lo declara recortado). El
   proyecto nuevo se lista al instante y se abre tras reiniciar
   (`restartRequired`); la persistencia verificada es el manifiesto
   releído tras el reinicio.
5. **Sin operación en el servidor local**: «Entrega» informa del
   estado derivado sin simular una entrega; «Flujo» del conjunto
   queda deshabilitado nombrado; «Filtros»/«Vistas» del conjunto
   enlazan al tablero de cada proyecto, donde existen los cajones
   de HDB-312.
6. **Residuo de controles nativos en `alta`**: 330 px en equipo y
   144 px en iteración (816 px constantes del rasterizador del
   prototipo dentro del panel en los tres tamaños).

## NOT_RUN y riesgos

- NOT_RUN: lector de pantalla real (sin SR en el entorno; queda la
  evidencia de foco/teclado/ARIA de los recorridos) y la pestaña
  «Flujo» conjunta (sin motor; control presente deshabilitado).
- El alta solo acepta raíces dentro del árbol del manifiesto: un
  proyecto legítimo fuera de ese árbol exige mover el manifiesto o
  el proyecto; el control no se relaja.
- Los distintivos Git/Boards de la tarjeta son derivados (rama
  presente y tareas abiertas restantes), no el resultado de una
  operación de sincronización: «Boards · Pendiente» significa
  «quedan tareas no terminadas», y «Entrega» no confirma nada.
- La sección de dependencias entre proyectos se muestra vacía con
  datos reales porque la semilla R9 las importó como NOT_IMPORTED;
  no se simulan filas del prototipo.

## Reproducción e integridad

```sh
cargo build --release --target x86_64-unknown-linux-gnu -j2 -p hodei-boards
python3 compat/runner/hdb313_receipt.py --kit /tmp/muse-r9-PeScm1
python3 compat/runner/hdb313_receipt.py --verify compat/evidence/hdb-313/receipt.json --kit /tmp/muse-r9-PeScm1
python3 compat/runner/hdb313_receipt.py --self-test
cargo test -p hodei-boards --test capability_traversal -j2
```

El focal pasó: `capability_traversal` 9/9 con 45 parches (salida en
`capability-traversal.txt`). Las capturas candidatas
`portfolio|multi|alta-{1440,1280,390}.png`, el manifiesto de
referencias y el recibo con digest están en esta carpeta.
