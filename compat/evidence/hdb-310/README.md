# HDB-310 — Cabecera, búsqueda y navegación de retorno (R9-03)

**Veredicto de producto: PASS** en los seis casos de `Visual.csv`
R9-03 (los dos estados «board» y «buscar» cumplen AC5 con bordes a 0 px,
planos a 0 y píxeles sobre el umbral ≤0,383 % frente al ≤1 %). El único
residuo material es la píldora de ámbito (148 px en «board»: 118 del
texto «Modo local» frente al «Demo local» del prototipo y 30 de los
iconos de historial deshabilitados al 42 %), descompuesto por elemento
en el recibo (`element_slices`, resto 0 en los seis casos).
**Integridad del arnés: PASS** (138 referencias verificadas contra
`SHA256SUMS`, semilla/CLI sin discrepancias, dos corridas idénticas,
ocho recorridos ejecutados y negativos detectados).

## Qué se entrega (parches `0038`–`0041` sobre `src/web`)

| Parche | Cambio |
| --- | --- |
| `0038` | `StudioTopBar.tsx` + `studio-topbar.css`: cabecera transversal del marco Studio (píldora «Modo local», miga de ámbito —proyecto o «Todos los proyectos»—, botón «Buscar · Ctrl K», separador, deshacer/rehacer deshabilitados sin revisión global, tema con la luna Lucide del prototipo y ajustes), cableada en `BrowserFrame` (en móvil lleva el botón «Menú» y sustituye a la cabecera externa), hoja de ficha a todo viewport en Studio (`TaskPageLayer`), miga de propietario oculta en Studio (`PageHeader`) y paddings del tablero a 23/14 px (`studio-board.css`) |
| `0039` | Panel lateral de búsqueda: colocación `side`, etiqueta de cierre y clases de overlay/caja en `Modal`; rama Studio en `SearchDialog` (mismo motor: debounce, cancelación de respuestas tardías y agrupación por proyecto/tipo; sin la respuesta anterior mientras la nueva busca; sugerencias de destinos en el orden de secciones del prototipo); evento de apertura y lista de secciones en `SideNavigation`; `studio-search.css` |
| `0040` | Corrección goldfish: al cerrar la hoja sin opener usable (apertura por enlace profundo o resultado de otro proyecto, donde el opener registrado es `body`) el foco vuelve al `main` de la página en vez de perderse en `body` (`TaskPageLayer`) |
| `0041` | Corrección goldfish: el motivo «sin revisión global disponible» entra en el nombre accesible de deshacer/rehacer, no solo en el `title` (`StudioTopBar`) |

Sin duplicar el motor: la búsqueda, sus grupos, el listbox con flechas
y los enlaces profundos a cada registro son los clásicos; Rust conserva
la autoridad de datos y permisos. La presentación clásica (sin
preferencia Studio) queda intacta: sin cabecera y con el diálogo
centrado. No se añaden paquetes al grafo JS. Manifiesto: 41 parches,
`all_match: true`; procedencia y huellas en
`crates/hodei-boards/assets/web/NOTICE.md` («Cabecera y búsqueda Studio
(HDB-310 / R9-03)»); el conteo de
`crates/hodei-boards/tests/capability_traversal.rs` se actualiza a 41
(s24 verde en la corrida focal persistida en
`capability-traversal.txt` de esta evidencia: 9/9).

## Método y regiones entregadas

Arnés `compat/runner/hdb310_receipt.py` (extiende `hdb314_receipt.py`):
semilla R9 reconstruida por CLI en un directorio temporal, servidor del
binario candidato en modo workspace (3 proyectos, HOD primero),
capturas Playwright/Chromium a 1440×900, 1280×720 y 390×844 con reloj
fijo `2026-12-29T12:00:00Z` y locale `en-US`, y recorridos reales con
relectura por CLI (`task view --json`) tras las escrituras; MCP
(`task_view` por stdio) solo aserta que el texto de la homónima ND
contiene el título (no hay relectura MCP universal).

- «board»: la banda de la cabecera cortada del rect del prototipo
  medido localmente (escritorio `x=[234,W)`, `y=[0,60)`; móvil
  `x=[0,W)`, `y=[0,99)` con las dos filas). El rail es R9-02 y la
  superficie bajo la banda R9-04; no se comparan.
- «buscar»: el propio panel — escritorio `x=[W-540,W)`, `y=[0,H)`;
  móvil a pantalla completa. La cabecera y el tablero atenuados bajo
  el fondo (`#111b3757`, el color del prototipo) se comparan como
  estado «board»; el fondo no entra en la región.
- Bandas diagnósticas en marcas DOM del prototipo local: en «board»,
  fila del menú / fila de acciones en móvil; en «buscar», cabecera /
  campo / sugerencias. El render local del prototipo coincide con los
  PNG del kit al 0,000 % en las seis regiones
  (`visual.same_rasterizer_kit_vs_local`): el rasterizador no explica
  ningún residuo.
- Descomposición por elemento: el *slicer* atribuye cada píxel sobre
  el umbral al primer grupo cuyo rect DOM del prototipo lo contiene
  (miga/menú/buscar/historial/tema/ajustes en «board»;
  cabecera/campo/sugerencias en «buscar»), persiste los conteos y los
  reconcilia con el total (`sum_pixels_over` + `remainder_pixels_over`
  = 0 en los seis casos).
- Bordes: rects DOM candidato frente a prototipo local (Δ máximo
  0,0 px en los seis casos; tolerancia ≤4 px CSS, ≤6 px en móvil).
  Planos: medianas RGB en puntos derivados de los rects (Δ 0 en los
  seis casos).

## Píxeles con diferencia máxima RGB > 32 (AC5: ≤1 % en la región)

| Caso | Región | miga | buscar | historial | tema | resto | Veredicto |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| board 1440×900 | 0,205 % (148 px) | 118 | 0 | 30 | 0 | 0 | REQUIERE_REVISIÓN |
| board 1280×720 | 0,236 % (148 px) | 118 | 0 | 30 | 0 | 0 | REQUIERE_REVISIÓN |
| board 390×844 | 0,383 % (148 px) | 118 | 0 | 30 | 0 | 0 | REQUIERE_REVISIÓN |

| Caso | Región | cabecera | campo | sugerencias | resto | Veredicto |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| buscar 1440×900 | 0,000 % (1 px) | 0 | 0 | 1 | 0 | REQUIERE_REVISIÓN |
| buscar 1280×720 | 0,000 % (1 px) | 0 | 0 | 1 | 0 | REQUIERE_REVISIÓN |
| buscar 390×844 | 0,010 % (34 px) | 0 | 0 | 34 | 0 | REQUIERE_REVISIÓN |

Inventario medido por caso (`control_inventory`): ningún control
interactivo ausente en los seis casos (buscar, historial, tema,
ajustes, menú, cerrar y campo presentes con rect). En «buscar» el
prototipo lista en el DOM 41 hits (18 secciones + proyectos, tareas y
documentos de la semilla) y el candidato 18 (las secciones visibles):
los 23 restantes quedan bajo el *fold* del panel en ambos lados y no
entran en la captura; el inventario los registra como `hits` ausente
en el conteo DOM, sin controles interactivos afectados.

## Recorridos (reales, con relectura CLI; MCP solo en la homónima ND)

| Recorrido | Resultado | Evidencia medida |
| --- | --- | --- |
| Dos homónimas, elegir por proyecto y volver con Escape | PASS | Par creado por CLI (HOD-116 y ND-103, mismo título); Ctrl+K enfoca el campo; el panel agrupa «Hodei Boards Tasks» y «NextDraw Tasks» con cada homónima y su enlace real; al elegir la ND la URL pasa a `/projects/nd/board/ND-103/tarea-homonima-r9-03`, la hoja muestra el título y Escape vuelve a `/projects/nd/board` y el foco al `main` (parche `0040`, asertado); la CLI relee ambos títulos y MCP solo aserta que `task_view` ND contiene el título |
| Escape desde el panel devuelve el foco | PASS | Abrir con el botón de la cabecera enfoca el campo; Escape cierra, la URL no cambia y el foco vuelve a `studio-search-open`; el panel vacío ofrece las 18 secciones del prototipo en orden |
| Respuesta tardía de otro proyecto (negativo) | PASS | Con las respuestas de ND retrasadas 1,5 s por interceptación real de ruta: la primera respuesta llega a los 1,73 s con la fila ND; al reescribir, las filas ND desaparecen mientras busca («Buscando…», 0 opciones ND) y la respuesta vacía tardía no las restaura; la búsqueda final por «expediente» solo muestra el grupo HOD esperado |
| Deshacer/rehacer deshabilitados sin revisión global (excepción AC3, ver abajo) | PASS (detección) | Ambos botones deshabilitados con el motivo también en su nombre accesible («sin revisión global disponible», parche `0041`) incluso tras escrituras reales; clics sintéticos no cambian nada: HOD-101 conserva su título por CLI antes/después. No se da por AC3 funcional: la aceptación de la excepción la registra el supervisor en el backlog al cerrar |
| Tema desde la cabecera | PASS | El conmutador alterna la clase `dark` del documento y vuelve al estado inicial |
| Ajustes desde la cabecera | PASS | El engranaje abre `/projects/nd/settings` («Settings») y el rail devuelve al tablero |
| Sugerencia de destino real | PASS | La sugerencia «Biblioteca» abre su vista declarada (`/projects/nd/library`, nombra R9-12) y cierra el panel |
| Fallback clásico (Studio desactivado) | PASS | Sin cabecera Studio; Ctrl+K abre el diálogo centrado clásico («Search») sin panel lateral |
| Lector de pantalla real | **NOT_RUN** | Sin lector de pantalla en el entorno; queda la evidencia de foco/teclado/ARIA de los recorridos |

Negativos API directos: la búsqueda por el token de la homónima
devuelve la tarea creada en cada proyecto (`search_hod_has_homonym` y
`search_nd_has_homonym`, con los ids asignados) y un `PUT` con
`expectedRevision` obsoleta sigue en 409 `TASK_CHANGED` sin mutar
HOD-101 (releído por CLI).

Integridad: 138 referencias verificadas contra `SHA256SUMS` (0
ausentes, 0 alteradas); CLI frente a semilla 0 discrepancias en ambas
corridas; determinismo Δ 0,000 en los seis casos; negativos fuera de
línea (recibo falsificado, referencia sustituida, región desplazada,
slices) detectados (`--self-test` PASS, `--verify` PASS); aislamiento
(backlog del usuario y árbol del repo sin cambios fuera de la
evidencia temporal) PASS.

## Excepciones (pendientes de revisión independiente, AC5)

1. **Regiones entregadas**: «board» es la banda de la cabecera y
   «buscar» es el panel lateral (R9-03). La superficie del tablero
   bajo el fondo (R9-04), el rail (R9-02) y la hoja de ficha (R9-07)
   no se comparan.
2. **Píldora de ámbito**: el prototipo muestra «Demo local» (su
   almacén en el navegador); el candidato sirve datos locales reales
   desde Rust y la píldora dice «Modo local», con el mismo rect
   (76×23 px). No hay equivalencia honesta de la etiqueta demo; su
   coste medido es el slice miga (118 px de glifos en los tres
   tamaños).
3. **Deshacer/rehacer deshabilitados**: Rust no ofrece una pila
   global de deshacer (solo revisiones por tarea con
   `expectedRevision` y compensaciones por cambio propuesto), así que
   no hay revisión válida global que deshacer ni efecto que confirmar.
   Los botones están presentes con el motivo en su nombre accesible
   y nunca simulan el efecto. Mapeo a AC5: son controles presentes
   pero inertes por ausencia de la operación en la autoridad Rust; la
   aceptación de esta excepción AC3 la registra el supervisor en el
   backlog al cerrar, no se da por AC3 funcional en esta evidencia.
   Su coste medido es el slice historial (30 px de glifos al 42 %).
4. **Sugerencias con texto**: en «buscar» con texto no vacío, las
   sugerencias de destino son enlaces del panel fuera del listbox de
   resultados (que conserva las opciones reales y la navegación con
   flechas); el estado vacío —el de las referencias— muestra las
   secciones como hits en el orden del prototipo. Los proyectos,
   tareas y documentos que el prototipo lista también en vacío
   aparecen en cuanto se escribe (búsqueda real por proyecto).
5. **Tema duplicado en el marco**: el toggle compacto de la fila de
   marca del rail (HDB-309) y el botón de la cabecera comparten el
   mismo contexto de tema y permanecen sincronizados.
6. **Lector de pantalla real: NOT_RUN** (sin SR en el entorno).

## Riesgos

- La cabecera es global del marco: en páginas distintas del tablero
  desplaza su contenido 60 px (dos filas en móvil); la miga de
  propietario de `PageHeader` se oculta en Studio para no duplicarla.
  El tablero conserva su altura inicial exacta (bordes del título sin
  cambios medidos por los rects de la banda).
- La restauración del foco al cerrar el panel depende del botón que
  lo abrió (capturado al abrir, como en el buscador clásico); si ese
  botón deja de existir, el foco no se fuerza a otro control.
- El texto de la última búsqueda persiste en el lateral entre
  aperturas (comportamiento clásico conservado): el panel reabre en
  el último resultado, no en las sugerencias vacías.

## Reproducción

```sh
# Kit R9 (mismo ZIP que en HDB-309/HDB-311/HDB-314) y binario release del worktree
unzip -o Hodei-Boards-Studio-R9.zip -d /tmp/muse-r9-hdb310
CARGO_BUILD_JOBS=2 cargo build --release --target x86_64-unknown-linux-gnu -j2 -p hodei-boards

python3 compat/runner/hdb310_receipt.py --self-test
python3 compat/runner/hdb310_receipt.py --binary /var/mnt/DiscoChino2-fast/cargo-targets/x86_64-unknown-linux-gnu/release/hodei-boards --kit /tmp/muse-r9-hdb310
python3 compat/runner/hdb310_receipt.py --verify compat/evidence/hdb-310/receipt.json
```

El bundle web se reconstruye con
`scripts/rebuild_web_bundle.py --oracle <checkout-oraculo> --write-assets
--out-manifest crates/hodei-boards/assets/web/manifest.json` (en un
worktree bajo `lab/worktrees/` conviene pasar `--oracle` explícito).
