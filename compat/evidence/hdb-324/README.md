# HDB-324 — R9-17 Mi trabajo y Agentes con la reserva real

Veredicto de producto **FAIL** e integridad del arnés **PASS**
(`receipt.json`; `--verify` lo comprueba: integridad PASS, veredicto
de producto el registrado). `mine` queda dentro de las tolerancias
AC5 en los tres tamaños (bordes ≤4 px CSS, ≤6 en móvil; planos ±5
RGB; ≤1 % de píxeles con diferencia máxima >32; sin controles
interactivos ausentes en los inventarios). `agents` queda en
**DIFERENCIA** en los tres tamaños, con bordes ≤1 px y planos 0: el
exceso es de **dato + suelo**, no de presentación, y se descompone
por slices abajo para su revisión independiente (AC5). Dos causas
medidas, ninguna cosmética:

- **Suelo del rasterizador del kit en Agents** (sin candidato:
  referencia del kit frente a prototipo renderizado localmente en
  este Chromium, `visual.same_rasterizer_kit_vs_local`): solo vive
  en `capsule_pre` (la fuente mono del kit no es la `ui-monospace`
  local). 1440×900: 11 982 px (**1,104 %** de la región, ya sobre
  el presupuesto del 1 %); 1280×720: 7 863 px (**1,044 %**);
  390×844: 0 px. En `mine` el suelo es 0 en los tres tamaños.
- **Dato del héroe**: el siguiente servido por el motor Rust
  (`preview_next`, el mismo de `task next`) es **HOD-101**
  (prioridad alta, estado inicial, sin bloqueos servidos), donde
  el prototipo pinta HOD-105 (en curso: fuera de la elegibilidad
  inicial del motor; sus dependencias cruzadas de la semilla del
  prototipo no se traducen en la semilla Rust). Rust conserva la
  autoridad: el panel muestra el héroe servido, y el coste vive en
  los slices `siguiente`, `selector_tarea`, `prioridad` y en el
  contenido de `capsule_pre` más allá del suelo.

| Estado | Tamaño | píxeles >32 | % región | Borde máx | Plano máx |
| --- | --- | ---: | ---: | ---: | ---: |
| mine | 1440×900 | 2 182 | 0.201 % | 0.0 px | 0 |
| agents | 1440×900 | 24 835 | 2.288 % | 1 px | 0 |
| mine | 1280×720 | 2 182 | 0.290 % | 0.0 px | 0 |
| agents | 1280×720 | 16 469 | 2.187 % | 1 px | 0 |
| mine | 390×844 | 1 043 | 0.317 % | 0.0 px | 0 |
| agents | 390×844 | 5 261 | 1.598 % | 1 px | 0 |

Las bandas y los `element_slices` cuadran en cada caso
(suma de grupos + resto = total; resto 1 287 px en `mine`
1440/1280 —franja del topbar compartido y huecos entre rects, no
atribuido—, 148 px en `mine` 390 y 211 px en `agents`):

- `mine`: tarjeta_1 518 px y carril_1 377 px en los tres tamaños;
  el resto es la franja superior compartida.
- `agents` 1440: `capsule_pre` 18 068 (suelo mono 11 982 +
  contenido de otra tarea), `siguiente` 3 652, `selector_tarea`
  1 294, `heroe` 828 (residuo de icono/texto), `ambito` 214
  (rótulo servido «Coordinación local» frente a «Simulación
  local»), `prioridad` 173. Presentación ajena al dato: ~1 350 px.
- `agents` 1280: `capsule_pre` 9 742, `siguiente` 3 610,
  `selector_tarea` 1 294, `heroe` 829, `ambito` 214, `prioridad` 173.
- `agents` 390: `siguiente` 2 186, `selector_tarea` 1 294,
  `heroe` 839, `ambito` 214, `prioridad` 173 (suelo 0: todo el
  exceso sobre el presupuesto —1 969 px— es dato del héroe).

## Alcance entregado

- **Rust** (`feat(api)`, commit previo): ruta local
  `GET /api/work/next?actor=…`, cara HTTP de `preview_next`
  (`task_claims.rs`): en local sirve la selección del motor sin
  reservar (`reserved: false`); en hosted compone la misma
  selección para el principal autenticado ignorando `?actor=`
  (elegibilidad por tarea visible vía el servicio hosted o la
  explicación sin servicio, mismo núcleo puro de ranking). Sin
  actor, 400. Focal persistido: `capability-traversal.txt`
  (`tests/work_next_http.rs`: la previsión no reserva; dos actores
  compiten y solo el primero reclama —el perdedor recibe 409 y
  no puede renovar ni liberar el lease ajeno—; renovar con
  generación equivocada no mueve el vencimiento; liberar y
  reclamar de nuevo; lease vencido que ya no renueva y se vuelve
  a reclamar).
- **Web** (parches `0100`–`0107`, bundle `all_match: true`, 107
  parches): la página **Agentes** (`StudioAgents`) sustituye el
  destino declarado `agents` con el marco Studio (desactivado:
  vista declarada intacta): héroe `task.next` servido, selector
  de tarea, motivos bloqueantes servidos («Sin impedimentos para
  este actor» en verde cuando la lista bloqueante servida está
  vacía), reserva con titular, estado, vencimiento y tiempo
  restante del lease, Reservar/Renovar/Liberar 30 min con diálogo
  de confirmación para liberar, evidencias (leer, añadir soporte
  declarado sin cambiar el estado, aceptar por criterio con la
  revisión servida como cerca) y cápsula de contexto proyectada
  desde datos servidos (el botón JSON descarga la cápsula Rust
  completa). Catálogo (con el conteo real servido, 52) y Consola
  JSON quedan reservados a R9-18 con aviso declarado. La ruta
  **`my-work`** monta el tablero Studio en modo mine (parche
  `0101`): pool del actor compartido (asignadas o reservadas con
  lease vigente) sobre el corpus transversal del workspace, con
  los campos de claim servidos en la lista y el informe
  `GET /api/work/my-work` en unión para hosted; cambiar de actor
  vacía la selección; las pestañas cambian layout sin navegar
  fuera de la ruta (parche `0102` conserva el orden del corpus:
  los ordinales por proyecto no son comparables entre proyectos).
  Con el marco desactivado, la página clásica `MyWorkPage` sigue
  intacta. Conteo del focal `capability_traversal`: 107, en verde
  en `capability-traversal.txt`.
- **Arnés**: `compat/runner/hdb324_receipt.py` (familia
  `hdb323_receipt.py`), esta evidencia y los focales persistidos.

## Decisiones de contrato (excepciones)

Declaradas en `exceptions` del recibo y acá en corto: región
entregada = contenido (rail R9-02 fuera; topbar R9-03 dentro, con
su residuo en el resto); la miga de `mine` nombra el proyecto
activo del marco («Hodei Boards») frente al «Todos los proyectos»
del prototipo global (el pool sí es multiproyecto: las cinco
tarjetas lo prueban); el ámbito de Agentes se declara honesto
(«Coordinación local») y queda fuera de las claves de borde,
medido en su slice; la cápsula visible proyecta la forma del
prototipo desde campos servidos («revision» lleva el hash
servido; el JSON descarga la cápsula Rust completa); sin
Transferir ni Relevo (no existe operación de transferencia en el
contrato: liberar + reservar por el nuevo actor); el filtro
«Listas para empezar» aplica el `isReady` servido frente a los
impedimentos locales del prototipo (apagado en la captura
prístina); suelo del kit en `capsule_pre` y héroe servido
HOD-101 frente a HOD-105, ambos arriba con su coste medido por
slice y por tamaño.

## Método de medida

Regiones entregadas: `mine`/`agents` = contenido `x=[234,W)`
escritorio / `x=[0,W)` móvil, `y=[0,H)`. Bandas y slices desde
landmarks DOM medidos sobre el prototipo renderizado localmente
en el mismo Chromium (sin tocar el kit; las referencias de
`pantallas/` se verifican por `Visual.csv`/`SHA256SUMS`).
Bordes contra ese render local, alcance
`MINE_EDGE_KEYS`/`AGENTS_EDGE_KEYS` (la pastilla de prioridad y
el ámbito quedan fuera por ser dato servido, medidos en slice).
Planos sobre puntos derivados de rects del prototipo. Dos
corridas deterministas de captura con métricas y veredictos
idénticos (`visual.run1`/`run2`, `determinism` en verde) y suelo
del kit medido sin candidato en cada tamaño
(`visual.same_rasterizer_kit_vs_local`).

## Recorridos y negativos (navegador real contra el binario Rust)

Sobre la copia workspace de laboratorio, dos contextos de
navegador compitiendo por la misma tarea (AC2), con el titular y
la vigencia **releídos por CLI** (`task explain --json`) y por
API tras cada paso, y diffs de disco persistidos (árbol de tareas
+ snapshot aparte del journal `backlog/.locks` y del almacén de
evidencias, que el snapshot de tareas no cubre):

- `lista_mine`: «Mi trabajo» con las cinco tarjetas del actor
  (HOD-101, ND-101, HOD-105, HOD-108, ND-102), resumen
  «5 visibles · 2 completadas», sin candados, y el informe
  `my-work` del proyecto HOD con sus tres ids.
- `cambiar_actor_vacia_contexto` (AC3b): con las cinco visibles
  seleccionadas («Acciones · 5»), cambiar el actor del rail a Ane
  deja solo sus tres tarjetas (HOD-102, HOD-106, HOD-109) y la
  selección vacía; volver a Ilargia repone las cinco.
- `panel_coordinacion`: héroe servido HOD-101, selector en
  HOD-101, «Sin impedimentos para este actor», «Reserva · Libre»,
  prioridad Alta, «Evidencias · 0», cápsula con la ref servida;
  el botón API local despliega el panel del perfil servido y la
  pestaña Catálogo declara R9-18 con las 52 entradas servidas.
- `competencia_dos_clientes` (AC2): Ilargia reserva HOD-105 desde
  la UI («quedan 27 h» en la captura del recorrido); la CLI relee
  titular Ilargia, generación 1 y el mismo vencimiento que la
  API; el disco de tareas no cambia y el journal sí
  (`backlog/.locks/claim-hod-105.json`). El segundo cliente (Ane,
  contexto aparte) ve «Solo el titular puede modificar la
  reserva» sin botón de reserva, y sus intentos directos de
  claim/renew/release reciben 409/400/400 sin mover titular ni
  vencimiento (releído por CLI).
- `liberar_y_desbloqueo`: liberar con confirmación devuelve
  «Reserva · Libre» y el botón de reserva; la CLI relee el estado
  `released`.
- `claim_entra_en_mi_trabajo`: reservar HOD-106 (asignada a Ane)
  como Ilargia la hace aparecer en «Mi trabajo» con su candado
  (6 visibles, releído por CLI); al liberar, la tarea sale del
  pool (5 visibles) y la CLI relee `released`.
- `evidencia_registrar_y_aceptar`: añadir soporte declarado a
  HOD-105 (queda Pendiente, sin cambiar su estado), aceptar el
  criterio (queda Aceptada; la API de evidencias muestra la
  aceptación), el almacén de evidencias cambia y el árbol de
  tareas no.
- `detalle_y_proponer_desde_agentes`: «Detalle» abre la ficha
  real («Recuperar el borrador al volver») y su «Proponer cambio»
  declara R9-20 sin simular la propuesta.
- `movil_mine_agents`: a 390 px, sin desborde horizontal en
  ninguna superficie y con el botón de reserva dentro del ancho.
- `clasico_mi_trabajo`: con el marco Studio desactivado (vía su
  evento propio), la página clásica `MyWorkPage` renderiza con su
  control de actor.
- Negativos por API directa (`negatives_api`, sobre HOD-103):
  `next` sin actor → 400; la previsualización no reserva
  (`reserved: false`, seleccionada = primera del ranking);
  claim sin actor → 400; el perdedor recibe 409 al reclamar y
  400/400 al renovar/liberar el lease ajeno, y renovar con
  generación equivocada → 409, todo sin mover el vencimiento
  (releído por elegibilidad); liberar correcto → `released`;
  lease de 1 s que vence (el titular ya no renueva: 400) y que
  otro actor toma (200) y libera. Los 14 `checks` están en verde.

`NOT_RUN` honestos y riesgos viven en las listas `not_run` y
`risks` del recibo (lector de pantalla real, pintura del anillo
de foco no asertada, perfil hosted gated en navegador —declarado
con evidencia de código más la cobertura `hosted_claims`
existente—, modo de un solo proyecto, transferencia de reserva
inexistente en el contrato, corrección independiente pendiente).

## Cómo reproducir

```sh
python3 scripts/rebuild_web_bundle.py --oracle <lab/backlog-md-oracle>  # all_match: true, patches_count: 107
cargo test -j2 -p hodei-boards --test work_next_http
cargo test -j2 -p hodei-boards --test capability_traversal s24
cargo build --release -j2 --target x86_64-unknown-linux-gnu -p hodei-boards
HDB324_KIT=<kit R9> python3 compat/runner/hdb324_receipt.py --binary <target/x86_64-unknown-linux-gnu/release/hodei-boards>
python3 compat/runner/hdb324_receipt.py --self-test
python3 compat/runner/hdb324_receipt.py --verify compat/evidence/hdb-324/receipt.json  # comprueba el recibo
```
