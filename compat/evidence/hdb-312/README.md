# HDB-312 — Aplicar filtros, consultas y lotes visibles (R9-05)

Evidencia de la entrega Studio de filtros, vistas por actor y lotes
visibles sobre el binario Rust, con el arnés
[`compat/runner/hdb312_receipt.py`](../../runner/hdb312_receipt.py)
(derivado de HDB-310). Sin push, sin merge y sin cierre de la tarea:
la revisión independiente decide sobre las excepciones.

## Veredictos separados

- **Integridad del arnés: PASS.** Referencias del kit verificadas por
  SHA-256 (138), semilla/CLI sin discrepancias en ambas corridas,
  determinismo run1/run2 en los 9 casos (Δ % = 0,0), aislamiento del
  backlog del usuario y del árbol (sin cambios fuera de `evidence/`),
  `--verify` y `--self-test` en verde. Salida de la corrida final:

  ```text
  HDB312 visual filtros 1440x900: REQUIERE_REVISION pct=0.153 edge_max=0.0 flat_max=0
  HDB312 visual vistas 1440x900: REQUIERE_REVISION pct=0.102 edge_max=0.0 flat_max=0
  HDB312 visual lote 1440x900: DIFERENCIA pct=1.198 edge_max=0.0 flat_max=0
  HDB312 visual filtros 1280x720: REQUIERE_REVISION pct=0.191 edge_max=0.0 flat_max=0
  HDB312 visual vistas 1280x720: REQUIERE_REVISION pct=0.127 edge_max=0.0 flat_max=0
  HDB312 visual lote 1280x720: DIFERENCIA pct=1.46 edge_max=0.0 flat_max=0
  HDB312 visual filtros 390x844: REQUIERE_REVISION pct=0.226 edge_max=0.0 flat_max=0
  HDB312 visual vistas 390x844: REQUIERE_REVISION pct=0.151 edge_max=0.0 flat_max=0
  HDB312 visual lote 390x844: REQUIERE_REVISION pct=0.482 edge_max=0.0 flat_max=0
  HDB312 product verdict: FAIL (...)
  HDB312 harness integrity: PASS failures=[]
  ```

- **Producto: FAIL numérico solo en «lote» de escritorio.**
  «filtros» y «vistas» están dentro de tolerancia en los tres tamaños
  (bordes 0,0 px, planos 0); «lote» móvil también. El exceso de
  «lote» en escritorio es superficie R9-04 heredada (descompuesta
  abajo), con los slices R9-05 (`pestanas`, `resumen`) a 0 px.
  Veredicto de producto registrado en el recibo: `FAIL`, pendiente de
  la revisión independiente como excepción justificada.

## Superficie entregada

Parches `0042` (cajones), `0043` (paddings móviles y foco) y `0044`
(sin asignar real y vistas por actor en servidor) sobre la serie
`0001..0041`, bundle reconstruido con `all_match: true`
(44 parches; focales persistidos en `capability-traversal.txt` y
`rust-focals.txt`: core experience 16/16 con el test nuevo de
distinción sin responsable/sin iteración, `work_experience` 14/14 y
`capability_traversal` 9/9):

- Rust (`fix(work)`): `WorkFilter.without_assignee_only` ejecutado
  en `matches`, parseado en la API (`withoutAssigneeOnly`) y en la
  CLI (`work saved-queries save --without-assignee`; el rechazo de
  la combinación con `--assignee` vive solo en la rama save: en
  `my-work` la combinación casa vacío sin rechazo, y el flag de
  guardado directo no se ejercita en este arnés — lo ejercitado es
  execute sobre el filtro conservado más `task list --unassigned`
  como oráculo sin responsable); `GET /work/saved-queries`
  acepta `?actor=` con comparación normalizada (sin parámetro
  devuelve la lista completa, como antes).

- `StudioFilterDrawer.tsx`: cajón «Organizar tareas» con borrador
  (Texto, Responsable, Hito, Agrupar tablero, Orden) que llega a la
  URL solo al pulsar «Aplicar», reutilizando `TaskPageFilters`,
  `laneMode` y la densidad persistida existentes. Sin autofocus en
  campos: el foco queda en el diálogo, como el `showModal` del
  prototipo.
- `StudioViewsDrawer.tsx`: «Mis vistas» por actor sobre
  `/api/work/saved-queries` (HDB-62): guardar la consulta actual,
  listar solo las del actor local vigente, reabrir ejecutándola en
  el servidor y aplicar su filtro conservado, eliminar tras
  confirmación en el cajón.
- `StudioBatchDrawer.tsx`: «Edición por lotes» solo visibles, con
  recuento de ocultas excluidas, cambio de estado y/o responsable
  (o archivar), confirmación «Confirmar lote» con IDs y cambio
  antes de aplicar, resultados por tarea con el motivo del servidor
  y «Reintentar solo fallidas» con revisiones releídas.
- `TasksPage` (Studio): cableado de los tres cajones, ejecución del
  lote con los endpoints existentes (`tasks/move`, `PUT` con
  `expectedRevision`, archivo por tarea) y conservación de la
  selección ante rechazo parcial. `Board`/`TaskList`: la barra de
  lote en línea de Studio abre el cajón; en Studio la selección ya
  no se poda al ocultar y ningún arrastre muta las ocultas. El
  clásico conserva panel en línea y barras.
- `studio-organize.css`: panel de 540 px a borde, paddings de
  escritorio 15/20 px y móviles 12/14 px como el prototipo.

## Regiones entregadas y medidas (AC4/AC5)

- `filtros`/`vistas`: solo el cajón lateral (escritorio
  `x=[W-540,W)`; móvil todo el viewport), recortado del rect del
  prototipo medido localmente. La superficie atenuada bajo el fondo
  es R9-04 y no entra.
- `lote`: la región de tablero de HDB-311 con todo visible
  seleccionado. Los slices separan lo R9-05 de lo heredado.

| Caso | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| filtros | 0,153 % REQUIERE | 0,191 % REQUIERE | 0,226 % REQUIERE |
| vistas | 0,102 % REQUIERE | 0,127 % REQUIERE | 0,151 % REQUIERE |
| lote | 1,198 % DIFERENCIA | 1,460 % DIFERENCIA | 0,482 % REQUIERE |

Bordes DOM: Δ máx 0,0 px en los 9 casos (tolerancia 4/6 px).
Planos: Δ máx 0 en los 9 casos. Sin controles ausentes ni recortados
en las regiones (inventario en el recibo).

Descomposición por slices con unión candidato/prototipo
(run1 = run2; resto 0 medido en todos los casos):

- `filtros` (los tres tamaños): cabecera 0, texto 0, acciones 0;
  interior de selects nativos 743 px (responsable 148, hito 197,
  agrupar 279, orden 119). REQUIERE_REVISION dentro del ≤1 %.
- `vistas`: cabecera 0, lista 0, guardar 494 px (496 en móvil).
- `lote`: `pestanas` 0 y `resumen` 0 en los tres tamaños;
  `lane_heads` 867/867/375, `hod101_hod102_cards` 1023 en los tres
  tamaños (en escritorio, idénticos a HDB-311: nombres de estado
  configurados y pills de dependencia ausentes por semilla);
  `hod104_zone` 1705/1605/0 (altura candidata −1,66 px, dy 0),
  `hod105_card` 3980/3783/0, `hod106_card` 4447/2799/0,
  `other_cards` 113/0/0 y `gaps_entre_tarjetas` 0 en los tres
  tamaños; resto 0 medido por columnas (left/middle/right). Δ exactos
  frente a HDB-311 según dictamen (unión): HOD-104 +738/+638,
  HOD-105 +1208/+1058, HOD-106 +1167/+379 a 1440/1280; el «resto
  +599/+612» es la diferencia entre el resto de la corrida 312
  anterior (712/612) y el resto del slicer de HDB-311 (113 a 1440:
  contenido 8310 − suma 8197; 0 a 1280 y a 390), no un delta de
  tarjetas. La atribución por banda perimetral procede del análisis
  del dictamen goldfish, no de una medición propia persistida (ver
  excepción 2); lo persistido aquí es la cascada de −1,66 px (altura
  de HOD-104 y dy de HOD-105/106 en los landmarks).

El mismo rasterizador (kit contra prototipo local en este Chromium)
mide 816 px constantes dentro del cajón en todos los tamaños: es
diferencia de render del prototipo, no del candidato (candidato
contra kit: resto 0 y bordes 0,0).

## Recorridos (reales, con relectura CLI tras cada escritura)

Los nueve en PASS, con la salida CLI/API persistida en el recibo:

1. `filtros_borrador_y_cotejo`: el borrador no toca el tablero hasta
   «Aplicar»; las IDs visibles tras aplicar responsable cotejan con
   `task list --json --assignee Ilargia --sort id`
   (HOD-101/105/108); el filtro de texto «expediente» iguala en IDs
   y orden exactos a `task list --search expediente`
   (HOD-101/102/106); «Limpiar» restablece campos y selección.
2. `vistas_guardar_reabrir_cotejo` (AC2): se guarda «R9-05 Ilargia»
   (`r9-05-ilargia`, owner Ilargia); la ejecución por API, por CLI
   (`work saved-queries execute`) y por `task list` coinciden en
   IDs y orden por id, y el tablero reabierto muestra ese conjunto
   en el orden exacto previo al guardado (`scopeMatches=true`).
3. `vistas_por_actor`: con el actor Ane la vista de Ilargia no
   aparece; al volver a Ilargia, sí.
4. `sin_asignar_cotejo`: «Sin asignar» se guarda como
   `withoutAssigneeOnly=true` (sin `assignee` ni
   `unassignedIterationOnly` en el filtro conservado); API = CLI
   (`work saved-queries execute`) = `task list --unassigned` =
   tablero (HOD-116, orden exacto al reabrir), y la consulta
   «sin iteración» devuelve un conjunto distinto y superconjunto
   (11 tareas). El flag directo de guardado CLI no se ejercita en
   este recorrido (ver Superficie).
5. `slug_colision`: guardar dos veces «Colision R9-05» desde la UI
   produce `colision-r9-05` y `colision-r9-05-2` (sufijo contra el
   registro global); un POST directo con el mismo id como Ane
   reemplaza la entrada (owner Ane): la regla real del POST HTTP
   queda ejercitada y registrada.
6. `lote_oculta_parte_visible` (AC2/AC3): seleccionadas las 3 de
   Ilargia, el texto «destino» oculta 2; el lote confirma
   `HOD-101 · En curso`, mueve solo esa (CLI: estado En curso) y
   las ocultas quedan intactas con título, estado y revisión
   idénticos antes/después (persistidos), con la selección
   conservada (`Acciones · 2`).
7. `lote_rechazo_parcial_reintento` (AC3): tres tareas nuevas; una
   edición CLI entre la confirmación y la ejecución deja obsoleta
   su revisión. Resultado: 2 aplicadas, 1 rechazada con el motivo
   del servidor (`Task … has changed…`), selección conservada
   (`Acciones · 1` persistido con el resumen y el estado de la
   fallida) y «Reintentar solo fallidas» completa solo esa:
   las revisiones de las ya aplicadas no cambian al reintentar
   (verificado por API) y por CLI las tres quedan con Mikel.
8. `lote_archivar_visibles`: archiva las 2 visibles y no toca la
   oculta seleccionada (CLI: `archived=true/false` y estado igual).
9. `fallback_clasico`: sin la preferencia Studio no hay topbar ni
   cajón de organización; el panel clásico en línea sigue operativo.

Negativos API directos: `PUT` con `expectedRevision` obsoleta →
409 `TASK_CHANGED` sin mutación (CLI); guardar una consulta sin
actor → 400; la vista del recorrido aparece en el listado;
`GET saved-queries?actor=Ilargia` devuelve solo owners de Ilargia
(4) mientras sin parámetro aparecen también los de Ane: el cajon
filtra en servidor por `?actor=`, sin vender aislamiento total
(ejecutar por id no comprueba propiedad; ver excepción 5).

Este arnés **no usa MCP**: cada campo afirmado se leyó de la CLI
(`task view/list --json`, `work saved-queries execute --json`) o de
la API local del servidor Rust. Nada se afirma desde aserciones
parciales de otra superficie.

## Excepciones propuestas para revisión independiente

1. **Regiones**: en `filtros`/`vistas` no entra la superficie
   atenuada (R9-04); en `lote` los slices separan lo R9-05 de lo
   heredado. Sin esta delimitación, el veredicto mediría trabajo de
   otras tareas.
2. **«Lote» en escritorio heredado (causa: dato)**: 1,198 %/1,460 %
   con `pestanas`/`resumen` a 0 y resto 0 medido por columnas. Δ
   exactos frente a HDB-311 (dictamen, unión): HOD-104 +738/+638,
   HOD-105 +1208/+1058, HOD-106 +1167/+379 a 1440/1280;
   `lane_heads` y tarjetas HOD-101/HOD-102 sí son idénticos a
   HDB-311 en escritorio (en móvil el rect difiere por ser otra
   pantalla del prototipo). El «resto +599/+612» del dictamen es la
   diferencia entre el resto de la corrida 312 anterior (712/612)
   y el resto del slicer de HDB-311 (113 a 1440: 8310−8197; 0 a
   1280 y a 390): un delta de restos entre corridas y slicers, no
   de tarjetas. La atribución por banda perimetral (+721/+777/+777
   a 1440, interior +17/+75/+42) procede del análisis del dictamen
   goldfish y no es medición propia persistida (sin clave ni
   código; tampoco cierra solo con banda más interior:
   777+75+352=1204≠1208 y 777+42+360=1179≠1167). La excepción se
   apoya en lo persistido: cascada de −1,66 px en los landmarks
   (altura de HOD-104, dy de HOD-105/106 en ambos tamaños),
   slices por zona con resto 0 e identidad acotada en escritorio;
   con la
   unión actual esos píxeles caen en `hod105_card`/`hod106_card` y
   `gaps_entre_tarjetas` mide 0. Pills de dependencia entre
   proyectos ausentes por semilla NOT_IMPORTED e id punteado
   HOD-104.1 completan el exceso. Se hereda la excepción de
   HDB-311.
3. **Agrupar/Orden acotados**: «Proyecto» (R9-06) y «Responsable»
   (sin motor) y el orden por prioridad/vencimiento quedan como
   opciones deshabilitadas nombradas sobre el orden manual del
   servidor. Controles presentes pero inertes por ausencia de la
   operación en la autoridad Rust; no simulan efecto.
4. **Vistas**: «Sin asignar» viaja como `withoutAssigneeOnly`
   ejecutado en Rust (corrección del mapeo anterior a sin
   iteración). Sin campo quedan fuera varias etiquetas, tipo,
   proyecto, prioridad, estados excluidos, listas para empezar,
   preguntas, «sin hito», la condición de iteración al reabrir en
   el tablero (se anuncia y no se acopla al responsable) y la
   presentación; el cajón lo anuncia cuando están activas.
5. **Residual de selects**: 743 px en «filtros» y 494 px en
   «guardar» de «vistas» (presentación nativa), dentro de
   REQUIERE_REVISION.
6. **IDs y actor**: el POST HTTP reemplaza por id entre actores
   (ejercitado por API directa), por lo que la UI sufija slugs
   contra el registro global. El listado del cajón lo filtra el
   servidor con `?actor=`; sin parámetro el endpoint devuelve
   todos los actores (Mi trabajo) y ejecutar por id no comprueba
   propiedad: no se afirma aislamiento total de servidor.

## NOT_RUN y riesgos

- NOT_RUN: lector de pantalla real (sin SR en el entorno; queda la
  evidencia de foco/teclado/ARIA de los recorridos) y las
  operaciones sin motor citadas en la excepción 3.
- El cajón de filtros de Studio cubre el subconjunto del prototipo;
  el resto de filtros permanece en la presentación clásica y en la
  URL/CLI.
- El lote no es atómico entre tareas (move + PUT por tarea): ante
  un rechazo parcial conserva selección y motivo y reintenta solo
  las fallidas en vez de revertir lo aplicado.

## Reproducción e integridad

```sh
cargo build --release --target x86_64-unknown-linux-gnu -j2 -p hodei-boards
python3 compat/runner/hdb312_receipt.py --kit /tmp/muse-r9-PeScm1
python3 compat/runner/hdb312_receipt.py --verify compat/evidence/hdb-312/receipt.json --kit /tmp/muse-r9-PeScm1
python3 compat/runner/hdb312_receipt.py --self-test
cargo test -p hodei-boards-core --lib -j2 experience
cargo test -p hodei-boards --test work_experience --test capability_traversal -j2
```

Los focales pasaron: core experience 16/16 (con
`without_assignee_only_is_distinct_from_iteration_only`),
`work_experience` 14/14 y traversal 9/9 con 44 parches (salidas en
`capability-traversal.txt` y `rust-focals.txt`). Las capturas candidatas
`filtros|vistas|lote-{1440,1280,390}.png`, el manifiesto de
referencias y el recibo con digest están en esta carpeta.
