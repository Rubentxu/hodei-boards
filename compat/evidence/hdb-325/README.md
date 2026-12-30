# HDB-325 — R9-24 Navegar desde métricas a la colección explicada

Veredicto de producto **PASS** e integridad del arnés **PASS**
(`receipt.json`; `--verify` lo comprueba: integridad PASS, veredicto
de producto el registrado). `stats` queda dentro de las tolerancias
AC5 en los tres tamaños (bordes 0.0 px, planos 0; ≤1 % de píxeles con
diferencia máxima >32; sin controles interactivos ausentes en los
inventarios). El suelo del rasterizador del kit en esta superficie
es **0 px** en los tres tamaños (`visual.same_rasterizer_kit_vs_local`:
kit frente a prototipo renderizado localmente en este Chromium), así
que no hay suelo que descomponer: todo el exceso sobre el fondo es
dato servido o vocabulario, medido por slices.

| Estado | Tamaño | píxeles >32 | % región | Borde máx | Plano máx |
| --- | --- | ---: | ---: | ---: | ---: |
| stats | 1440×900 | 10 509 | 0.968 % | 0.0 px | 0 |
| stats | 1280×720 | 4 328 | 0.575 % | 0.0 px | 0 |
| stats | 390×844 | 831 | 0.252 % | 0.0 px | 0 |

Las bandas y los `element_slices` cuadran en cada caso
(suma de grupos + resto = total; el resto de 148 px en los tres
tamaños vive entero en la franja del topbar compartido
(y=24..35 en escritorio), no en huecos entre rects):

- `stats` 1440: `atencion_fila_1` 3 497, `atencion_fila_2` 3 489 y
  `atencion_fila_3` 2 692 (dato de atención servido, ver
  Excepciones), `tarjeta_estado_3` 416 y `tarjeta_estado_1` 267
  (rótulos de estado servidos «Terminada»/«Pendiente» frente a
  «Hecho»/«Por hacer» del prototipo). El resto de slices: 0.
- `stats` 1280: `atencion_fila_1` 3 497 (las filas 2 y 3 caen bajo
  el pliegue de 720 px y sus rects recortados atribuyen 0),
  `tarjeta_estado_3` 416, `tarjeta_estado_1` 267.
- `stats` 390: `tarjeta_estado_3` 416 y `tarjeta_estado_1` 267; la
  sección de atención queda bajo el pliegue (0 por recorte).

## Alcance entregado

- **Rust** (`feat(api)`, commits previos): contrato mínimo nuevo en
  el motor de experiencia (`work_experience/queries.rs`), reutilizando
  el corpus autorizado y el mapa de claims existentes:
  `GET /api/work/statistics?actor=…` sirve el resumen calculado en
  Rust (total, desgloses por estado/prioridad/responsable con
  `sharePercent` ya dividido —0.0 con corpus vacío, nunca NaN— y la
  lista de atención con motivos servidos: dependencias sin terminar
  o ausentes, reserva de otro titular, pregunta sin respuesta);
  `GET /api/work/statistics/collection?actor=…` sirve la colección
  explicada tras un indicador (`status=`, `assignee=`, `priority=`,
  `attention=true`, `task=` para bloqueos de una tarea), con el
  motivo de pertenencia de cada tarea concreta según el contrato
  real y el total igual al cardinal por construcción. Sin actor:
  400. Ámbito ajeno (mismatch del shell): cobertura `unknown` con
  total `null`, nunca cero. En hosted ambos endpoints componen el
  mismo núcleo sobre el corpus visible del principal verificado
  ignorando `?actor=`. Focal persistido: `work-statistics-http.txt`
  (`tests/work_statistics_http.rs`: resumen y colecciones por
  estado/responsable/prioridad/atención/bloqueos con cuadre contra
  el cubo del resumen, colección vacía verdadera y proyecto vacío
  con shares 0.0 finitos).
- **Web** (parches `0109`–`0114`, bundle `all_match: true`, 114
  parches): la ruta `statistics` monta `StudioStatistics` con el
  marco Studio activo (con el marco desactivado, la página clásica
  `Statistics` sigue intacta): tarjetas de estado, columnas de
  Responsable y Prioridad y «Trabajo que requiere atención» espejo
  del prototipo, todos los indicadores navegables a la colección
  explicada en la propia página, con los chips de origen visibles
  (Proyecto, Actor, filtro de origen servido y total) y botón
  «Volver» que restaura el resumen conservando ámbito y filtros.
  Ningún agregado se calcula en el cliente: conteos, shares,
  motivos y pertenencias llegan servidos por Rust. Conteo del
  focal `capability_traversal` (s24): 114, en verde en
  `capability-traversal.txt`.
- **Arnés**: `compat/runner/hdb325_receipt.py` (familia
  `hdb324_receipt.py`), esta evidencia y los focales persistidos.

## Decisiones de contrato (excepciones)

Declaradas en `exceptions` del recibo y acá en corto: región
entregada = contenido (rail R9-02 fuera; topbar R9-03 dentro, con su
residuo en el resto); los rótulos de estado son los configurados
servidos («Pendiente», «En curso», «Terminada») frente al vocabulario
local del prototipo («Por hacer», «En curso», «Hecho») —dato de
configuración, no presentación; coste medido en
`tarjeta_estado_1/3`. La atención servida por Rust sobre el corpus
del proyecto activo es HOD-103 (pregunta abierta), HOD-104 (reserva
de Ada) y HOD-104.1 (espera a HOD-101): las dependencias cruzadas de
la semilla del prototipo (HOD-101 → ND-101, HOD-102 → PK-101) no
tienen almacén único en Rust y el constructor no las importa como
dependencias (quedan como enlaces en el id-map), así que el motor no
puede derivarlas en esta página; Rust conserva la autoridad y el
coste vive en los slices `atencion_*`. Las filas de atención
(`attention_row_1/2/3`) quedan fuera de las claves de borde en
**todos** los tamaños, no solo en móvil (`STATS_EDGE_KEYS` no
incluye ninguna fila de atención ni en escritorio ni en móvil);
en escritorio la exclusión es inocua (dy=0,0 medido en las tres
filas) y en móvil la altura de cada fila depende del contenido
servido (los chips y el título envuelven distinto), por eso su
coste se mide en los slices. El botón
«Vincular» abre la ficha real de la tarea (donde las dependencias se
editan con el contrato real); no se simula el diálogo local del
prototipo porque ese diálogo es R9-09, y la navegación a bloqueos se
ejerce con los chips de bloqueador de cada fila.

## Método de medida

Región entregada: `stats` = contenido `x=[234,W)` escritorio /
`x=[0,W)` móvil, `y=[0,H)`. Bandas y slices desde landmarks DOM
medidos sobre el prototipo renderizado localmente en el mismo
Chromium (sin tocar el kit; las referencias de `pantallas/` se
verifican por `Visual.csv`/`SHA256SUMS`). Bordes contra ese render
local, alcance `STATS_EDGE_KEYS`. Planos sobre puntos derivados de
rects del prototipo (papel de tarjeta y caja, verde de barra
`#20ac8c`). Dos corridas deterministas de captura con métricas y
veredictos idénticos (`visual.run1`/`run2`, `determinism` en verde)
y suelo del kit medido sin candidato en cada tamaño
(`visual.same_rasterizer_kit_vs_local`, 0 px en los tres).

## Recorridos y negativos (navegador real contra el binario Rust)

Sobre la copia workspace de laboratorio (más el proyecto vacío VAC
creado por el arnés solo en la copia), con las colecciones releídas
por API y comparadas contra una **consulta independiente por CLI**
(`task list --json` filtrado en el arnés por estado/responsable y
por las dependencias declaradas), y el árbol de disco verificado
por SHA antes y después de navegar (sin cambios):

- `carga_por_equipo_coleccion` (AC1/AC2): el indicador Ilargia abre
  su colección con los chips visibles («Proyecto: Hodei Boards»,
  «Actor: Ilargia», «Responsable: Ilargia», «3 tareas») e IDs
  HOD-101, HOD-105, HOD-108 —exactamente el conjunto CLI por
  responsable, el de la API y el cardinal del cubo del resumen (3)—,
  con el motivo servido en cada fila. El árbol no cambia.
- `bloqueo_coleccion_explicada` (AC1/AC2): el chip bloqueador
  HOD-101 de la fila HOD-104.1 abre «Bloqueos de HOD-104.1» con
  [HOD-104.1, HOD-101]; la CLI confirma la dependencia declarada y
  el estado Pendiente del bloqueador. El árbol no cambia.
- `volver_mantiene_ambito_y_filtros` (AC2): «Volver» restaura el
  resumen con los conteos 4/3/3 intactos; reabrir el mismo
  indicador re-sirve los mismos chips e IDs, y el indicador de
  estado Pendiente resuelve al conjunto CLI [HOD-101, HOD-102,
  HOD-103, HOD-104.1].
- `cero_datos_sin_dividir_por_cero` (AC3, UI real): sobre el
  proyecto vacío VAC las tarjetas pintan 0/0/0, las barras al 0 %
  (ningún NaN/Infinity en el DOM) y la colección de un indicador
  vacío muestra «Sin tareas en esta colección.» con total 0.
- `cobertura_incompleta_no_es_cero` (AC3, UI real): reclamando un
  ámbito de shell ajeno por la API real del marco, la página pinta
  el banner «Cobertura incompleta» sin tarjetas que afirmen
  totales; al restaurar el ámbito vuelven los conteos 4/3/3.
- `movil_stats`: a 390 px sin desborde horizontal y con la primera
  tarjeta dentro del ancho.
- `clasico_estadisticas`: con el marco Studio desactivado (vía su
  evento propio), la página clásica `Statistics` renderiza (texto
  «Total tasks») y la página Studio desaparece.
- Negativos por API directa (`negatives_api`): resumen y colección
  sin actor → 400; resumen crudo sin NaN/Infinity (total 10,
  estados 4/3/3, Ilargia 3); el cubo Pendiente y su colección
  cuadran con la CLI (4); responsable inexistente → colección 0
  verdadera con cobertura completa; proyecto VAC → total 0 con
  shares 0.0 y atención vacía; ámbito ajeno → total `null`,
  cobertura `unknown`, parcial verdadero y colección sin ítems
  (incompleto, nunca cero), restaurado a total 10. Los 11 `checks`
  están en verde.

`NOT_RUN` honestos y riesgos viven en las listas `not_run` y
`risks` del recibo (lector de pantalla real, pintura del anillo de
foco no asertada, perfil hosted gated en navegador —sin recorrido
de navegador hosted; las ramas hosted componen el mismo núcleo
autorizado sobre el corpus visible—, corrección independiente
pendiente).

## Correcciones del dictamen goldfish (ola posterior)

Dictamen: APTO CON SALVEDADES, con PASS numérico verdadero
(margen 345 px a 1440). Correcciones aplicadas sin re-medir
píxeles: el parche `0114` no altera el render de las capturas
locales (shares finitos, totales conocidos, tareas presentes en
la lista de la página y principal servido igual al actor local),
y el CSS del bundle queda byte a byte idéntico
(`be52d417…`); el margen a 1440 se mantiene en 345 px.

- **Focal gated nuevo** (`work-statistics-hosted.txt`; test
  `hdb325_work_statistics_gated_scopes_corpus_and_ignores_actor_param`
  en `hosted_authorization/local_api.rs`): sin credenciales →
  401 del guard en ambos endpoints; principal verificado de
  otra cuenta → 404 uniforme del guard; alice (solo TASK-1
  legible) → total 1 sobre el corpus visible, cubos y colección
  sin ids ni títulos ajenos (TASK-2/10/12, Beta/Gamma/Delta y
  bruno ausentes del cuerpo), y `?actor=` ajeno no mueve el
  cálculo (cuerpos idénticos; el `principal` servido es el
  sujeto verificado). Declarado sin ejecutar: la rama 404
  `task not found` de los handlers
  (`get_work_statistics` / `get_work_statistics_collection` en
  `interfaces/local_api.rs`) es defensa en profundidad
  inalcanzable vía `router()`, porque `guard_host` responde
  antes (401 sin credenciales, 404 por cuenta ajena); ese
  cuerpo exacto queda como evidencia de código, no como
  cobertura ejecutada.
- **Atribución del resto corregida** en este README, en el
  runner y en la prosa del recibo (números intactos, digest
  recomputado): los 148 px viven enteros en la franja del
  topbar (y=24..35 en escritorio), no en huecos entre rects.
  La exclusión de las filas de atención de las claves de borde
  aplica en todos los tamaños (en escritorio, inocua:
  dy=0,0 medido en las tres filas).
- **`task=` declarado, semántica intacta**: `task=` selecciona
  la tarea dependiente y sus bloqueadores e ignora los demás
  filtros en silencio; no hay evidencia de consumidor que los
  combine (la UI nunca combina filtros ni abre `task=` sin un
  bloqueador vivo), así que no se cambia el contrato y se
  corrige la doc del endpoint, que ahora declara la precedencia
  de `task=` y la composición conjuntiva del resto.
- **Parche `0114`** (bundle reconstruido `all_match: true`, 114
  parches, NOTICE sin cambios): (a) el `aria-label` de
  `ProgressTrack` dice «total desconocido» cuando el total es
  `null`, nunca 0; (b) un share no finito ya no se dibuja como
  0 % silencioso: no hay div de relleno y el label añade
  «(porcentaje desconocido)»; (c) `openTaskById` muestra un
  error visible (`role=alert`) si la tarea no está en la lista
  de la página. Chip «Actor» alimentado del principal servido
  (`collection.principal ?? summary.principal ?? actor`): en
  local coincide con el actor pedido (sin cambio de píxeles) y
  en hosted muestra el principal verificado que usa el cálculo.
  JS del bundle tras la reconstrucción: `61cbffd6…`. En el
  recibo solo se han actualizado esos dos sha medidos (JS y
  manifiesto) y las dos prosas de atribución, con el digest
  recomputado por la función del propio runner; el bloque
  `binario` y las medidas visuales describen la corrida previa
  a esta corrección.

## Trazabilidad del binario

La corrida se ha hecho con el binario limpio de `scripts/build_once.py`
(árbol limpio, `CARGO_BUILD_JOBS=2`, target dedicado propio):

- `binario.version_line`: `hodei-boards 0.1.0 (revision
  42e735ffee04, profile release)` —sin `-dirty`—.
- `binario.build_once_artifact_matches: true`, con
  `build_once_source_sha` = `42e735ffee045e865dc5e22f308afe7a608fae34`
  (HEAD de código de esta entrega: contrato Rust, parches
  `0109`–`0113`, focales y arnés ya commiteados) y SHA-256 del
  artefacto `3ef486b7…407b2` (copia propia en temporal para el arnés).
- Equivalencia con el HEAD final: tras ese SHA solo cambian esta
  evidencia y los focales de verificación persistidos; el Rust de
  producto y el bundle son idénticos a los del binario (mismos
  hashes de bundle en el recibo: JS `e372b566…fb683`). El recibo no
  puede llevar el SHA del commit de evidencia que lo contiene sin un
  segundo build en cadena; queda declarado así en vez de fingir la
  igualdad.

## Cómo reproducir

```sh
python3 scripts/rebuild_web_bundle.py --oracle <lab/backlog-md-oracle> --write-assets --out-manifest crates/hodei-boards/assets/web/manifest.json  # all_match: true, patches_count: 114
cargo test -j2 -p hodei-boards --test work_statistics_http
cargo test -j2 -p hodei-boards --test capability_traversal s24
cargo test -j2 -p hodei-boards --test hosted_authorization -- hdb325_work_statistics_gated
CARGO_BUILD_JOBS=2 python3 scripts/build_once.py  # árbol limpio; escribe target/hdb279-receipt.json
HDB325_KIT=<kit R9> python3 compat/runner/hdb325_receipt.py --binary <copia temporal del binario build_once>
python3 compat/runner/hdb325_receipt.py --self-test
python3 compat/runner/hdb325_receipt.py --verify compat/evidence/hdb-325/receipt.json  # comprueba el recibo
```
