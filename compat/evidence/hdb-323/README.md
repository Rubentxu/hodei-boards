# HDB-323 — R9-15 Planificación: hitos y ciclos con previsualización

Veredicto de producto **PASS** e integridad del arnés **PASS**
(`receipt.json`, sha256 en la cabecera del recibo; `--verify` lo
comprueba). Las seis superficies `plan`/`asignar` de `Visual.csv`
(R9-15) quedan dentro de las tolerancias AC5 (bordes ≤4 px CSS,
≤6 en móvil; planos ±5 RGB; ≤1 % de píxeles con diferencia máxima
>32) en 1440×900, 1280×720 y 390×844, sin controles ausentes ni
recortados (inventarios `control_inventory` del recibo). El suelo
del rasterizador del kit medido sin candidato
(`visual.same_rasterizer_kit_vs_local`) es **0 píxeles** sobre el
umbral en los seis casos: no hay suelo atribuible al kit en R9-15.

| Estado | Tamaño | píxeles >32 | % región | Borde máx | Plano máx |
| --- | --- | ---: | ---: | ---: | ---: |
| plan | 1440×900 | 3 852 | 0.355 % | 0.0 px | 0 |
| asignar | 1440×900 | 2 294 | 0.472 % | 0.0 px | 0 |
| plan | 1280×720 | 3 759 | 0.499 % | 0.0 px | 0 |
| asignar | 1280×720 | 2 294 | 0.590 % | 0.0 px | 0 |
| plan | 390×844 | 2 096 | 0.637 % | 0.0 px | 0 |
| asignar | 390×844 | 2 294 | 0.697 % | 0.0 px | 0 |

Las bandas y los `element_slices` de cada caso (suma + resto =
total de la región, sin resto sin atribuir) descomponen el residuo:
cabecera derivada (dato, ver excepciones), rótulo del selector de
hito y texto de la iteración destino en `asignar`, y el rótulo
`HOD-104.1` frente a `HOD-116` del prototipo (dato de la semilla:
la subtarea de HOD-104 recibe el id con punto en Rust y conserva
su sitio por ordinal, como ya miden HDB-311/322).

## Alcance entregado

- **Rust** (`feat(api)`, commit previo): rutas locales
  `POST /api/work/team-plan/preview` y `/apply`, caras HTTP del
  motor existente `planning_preview.rs`
  (`preview_team_plan_local` / `apply_team_plan_local`): la
  previsualización es la previsión del motor (el cliente no
  estima nada en paralelo; solo cuenta el reparto por equipo de
  las entradas servidas), el omitir hito es `Keep` (conserva) y
  distinto de limpiar, y aplicar cerca cada tarea con la revisión
  servida en la previsión. En el perfil hosted responden ausencia
  uniforme, como el resto de edits locales. Focal persistido:
  `capability-traversal.txt` (`tests/team_plan_http.rs`, 2
  pruebas: la previsión no escribe y al aplicar se conserva el
  hito omitido; la revisión obsoleta degrada a conflicto sin
  escribir y el equipo vacío es 400).
- **Web** (parches `0093`–`0098`, bundle `all_match: true`, 98
  parches): la ruta `milestones` monta `StudioPlanning` con el
  marco Studio activo (con el marco desactivado renderiza intacta
  la página clásica `MilestonesPage` con las mismas props que ya
  pasaba `App`). La página pinta hitos con progreso y fecha,
  tareas en orden de ordinal con iteración y avatar (la misma
  ordenación de las columnas del tablero), caja «Sin hito»,
  diálogo de hito (crear/editar) sobre
  `POST`/`PUT /api/milestones`, archivado con confirmación
  honesta (archivar en Rust no toca las tareas; el prototipo
  limpiaba la referencia y así lo prometía su confirmación) y
  «Ver por hitos» hacia el tablero sin tocar sus carriles. El
  panel «Planificar un lote» conserva la estructura del
  prototipo (hito, iteración, casillas) y el equipo se elige en
  el paso de previsualización («Actualizar equipo» reejecuta la
  previsión del motor y refresca el reparto), sin desplazar
  ningún borde del formulario. Con el marco desactivado, la
  página clásica sigue siendo la autoridad.
- **Arnés**: `compat/runner/hdb323_receipt.py` (familia
  `hdb322_receipt.py`), esta evidencia y el conteo de parches del
  focal `capability_traversal` (98, en verde en
  `capability-traversal.txt`).

## Decisiones de contrato (excepciones)

Declaradas en `exceptions` del recibo y acá en corto: cabecera de
iteración/equipo derivada por tarea frente a los campos de
proyecto del prototipo (sin contrapartida en el modelo; la línea
queda fuera de `PLAN_EDGE_KEYS` porque su ancho es un dato);
selector de hito con «Conservar hito actual» por defecto
(AC3: omitir conserva, distinto de «Sin hito» del prototipo que
limpiaba); campo Equipo en la previsualización (AC1: la
distribución por equipo se muestra antes de confirmar; el
formulario no se desplaza); archivado honesto frente a la
promesa del prototipo; id `HOD-104.1` de la semilla frente a
`HOD-116` del prototipo. El suelo del kit medido es 0 píxeles en
los seis casos.

## Método de medida

Regiones entregadas: `plan` = contenido `x=[234,W)` escritorio /
`x=[0,W)` móvil, `y=[0,H)` (el rail es R9-02); `asignar` = panel
de 540 px `x=[W-540,W)` escritorio / completa en móvil. Bandas y
slices desde landmarks DOM medidos sobre el prototipo renderizado
localmente en el mismo Chromium (sin tocar el kit). Bordes contra
ese render local, alcance `PLAN_EDGE_KEYS`/`ASIGNAR_EDGE_KEYS`.
Planos sobre puntos derivados de rects del prototipo. Dos
corridas deterministas de captura con métricas idénticas
(`visual.run1`/`run2`).

## Recorridos y negativos (navegador real contra el binario Rust)

Sobre la copia workspace de laboratorio y con diffs de árbol
completo persistidos por recorrido (`journeys`):

- `lista_plan`: cajas, contadores 3/9 y 0/1, entrega 2027-01-15,
  orden por ordinal, cabecera derivada honesta y avatares.
- `crear_hito`: «Nuevo hito» → «Hito de laboratorio» →
  `POST /api/milestones`; la caja aparece, la API lo lista con su
  fecha y `milestone list` de la CLI lo confirma; el disco solo
  gana el fichero del hito.
- `mover_ciclo_omitir_hito` (AC2+AC3a): con el selector de hito en
  «Conservar» por defecto, HOD-101/102 a «Ciclo 13» → la
  previsualización muestra el reparto («Sin equipo · 2 tareas») y
  por tarea iteración/milestone conservado; al confirmar, la
  previsión y el informe aplicado coinciden campo a campo
  (`preview_applied_comparison`), se releen por el backlog API y
  por `plan iteration --json` de la CLI, el milestone no cambia
  en la API de tareas y el disco solo toca los dos ficheros.
- `confirmar_seleccion_equipo` (AC1/AC2): HOD-104/105 al hito
  creado, «Ciclo 13» y equipo Plataforma elegidos en la
  previsualización → reparto «Plataforma · 2 tareas» antes de
  confirmar; previsión = aplicado, releído por API (hito, equipo,
  iteración) y por `plan backlog --json`; el disco solo toca los
  dos ficheros.
- `concurrencia_avisa` (AC3b): con la previsualización abierta
  para HOD-106 → «Ciclo 14», la CLI edita el título; al confirmar,
  la entrada degrada a `conflict`, el panel avisa («cambió desde
  la previsualización y no se aplicaron») sin éxito falso, el
  disco conserva el título concurrente y la iteración anterior,
  y solo cambió el fichero editado por la CLI.
- `tarea_desde_plan`: el título abre la ficha Studio y Escape
  vuelve a la planificación.
- `tablero_preservado`: «Ver por hitos» entra al tablero con sus
  tres carriles y tarjetas; al volver, el contador de la caja
  refleja las asignaciones (3/7).
- `movil_asignar`: panel completo a 390 px sin desborde horizontal.
- `clasico_renderiza`: con la preferencia Studio a «false» (vía el
  evento propio del marco, porque el script de arranque del
  contexto la resiembra en cada navegación) la página clásica
  `Milestones` renderiza intacta.
- Negativos por API directa (`negatives_api`, sobre HOD-104.1):
  previsualizar omitiendo el hito conserva y no escribe nada
  (árbol idéntico); previsualizar con limpiar tiene la forma
  `toMilestone: null` sin escribir; aplicar con revisión cero
  degrada a conflicto sin escribir; aplicar con la revisión de
  la previsión aplica lo previsto (backlog API y
  `plan iteration --json` lo confirman) conservando el hito;
  equipo vacío → 400; tarea inexistente → informe sin entrada
  `apply` y sin escritura.

`NOT_RUN` honestos y riesgos viven en las listas `not_run` y
`risks` del recibo (lector de pantalla real, pintura del anillo
de foco no asertada en este arnés salvo el foco inicial ejercitado
por teclado, perfil hosted de las rutas nuevas, modo de un solo
proyecto, corrección independiente de excepciones pendiente).

## Cómo reproducir

```sh
python3 scripts/rebuild_web_bundle.py --oracle <lab/backlog-md-oracle>  # all_match: true, patches_count: 98
cargo test -j2 -p hodei-boards --test team_plan_http
cargo test -j2 -p hodei-boards --test capability_traversal s24
cargo build --release -j2 --target x86_64-unknown-linux-gnu -p hodei-boards
HDB323_KIT=<kit R9> python3 compat/runner/hdb323_receipt.py --binary <target/x86_64-unknown-linux-gnu/release/hodei-boards>
python3 compat/runner/hdb323_receipt.py --verify  # comprueba el recibo
```
