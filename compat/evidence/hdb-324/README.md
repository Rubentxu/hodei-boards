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
| agents | 1440×900 | 25 224 | 2.324 % | 1 px | 0 |
| mine | 1280×720 | 2 182 | 0.290 % | 0.0 px | 0 |
| agents | 1280×720 | 16 865 | 2.239 % | 1 px | 0 |
| mine | 390×844 | 1 043 | 0.317 % | 0.0 px | 0 |
| agents | 390×844 | 5 747 | 1.746 % | 1 px | 0 |

Las bandas y los `element_slices` cuadran en cada caso
(suma de grupos + resto = total; resto 1 287 px en `mine`
1440/1280 —franja del topbar compartido y huecos entre rects, no
atribuido—, 148 px en `mine` 390 y 211 px en `agents`):

- `mine`: tarjeta_1 518 px y carril_1 377 px en los tres tamaños;
  el resto es la franja superior compartida.
- `agents` 1440: `capsule_pre` 17 971 (suelo mono 11 982 +
  contenido de otra tarea), `siguiente` 3 652, `selector_tarea`
  1 294, `heroe` 828 (residuo de icono/texto), `ambito` 214
  (rótulo servido «Coordinación local» frente a «Simulación
  local»), `prioridad` 173, `motivo` 486 (texto acotado
  «Sin impedimentos bloqueantes» del parche `0108` frente al
  «Sin impedimentos» corto del prototipo; ver Trazabilidad).
  Presentación ajena al dato: ~1 840 px.
- `agents` 1280: `capsule_pre` 9 652, `siguiente` 3 610,
  `selector_tarea` 1 294, `heroe` 829, `ambito` 214, `prioridad` 173, `motivo` 486.
- `agents` 390: `siguiente` 2 186, `selector_tarea` 1 294,
  `heroe` 839, `ambito` 214, `prioridad` 173, `motivo` 486 (suelo 0:
  todo el exceso sobre el presupuesto es dato del héroe más el
  texto acotado del motivo).

## Alcance entregado

- **Rust** (`feat(api)`, commit previo): ruta local
  `GET /api/work/next?actor=…`, cara HTTP de `preview_next`
  (`task_claims.rs`): en local sirve la selección del motor sin
  reservar (`reserved: false`); en hosted compone la misma
  selección para el principal autenticado ignorando `?actor=`
  (elegibilidad por tarea visible vía el servicio hosted o la
  explicación sin servicio, mismo núcleo puro de ranking). Sin
  actor, 400. Focales persistidos: `work-next-hosted.txt`
  (corrección goldfish 2: servidor gated con política v2 por
  principal —sin `?actor=` manda el principal, `?actor=` ajeno
  ignorado con la selección del principal, cuenta ajena con el
  mismo 404 uniforme—; `hosted_claims::authority::work_next_hosted_principal_rules_over_actor_param`)
  y `capability-traversal.txt`
  (`tests/work_next_http.rs`: la previsión no reserva; dos actores
  compiten y solo el primero reclama —el perdedor recibe 409 y
  no puede renovar ni liberar el lease ajeno—; renovar con
  generación equivocada no mueve el vencimiento; liberar y
  reclamar de nuevo; lease vencido que ya no renueva y se vuelve
  a reclamar).
- **Web** (parches `0100`–`0108`, bundle `all_match: true`, 108
  parches): la página **Agentes** (`StudioAgents`) sustituye el
  destino declarado `agents` con el marco Studio (desactivado:
  vista declarada intacta): héroe `task.next` servido, selector
  de tarea, motivos bloqueantes servidos («Sin impedimentos
  bloqueantes» en verde cuando la lista bloqueante servida está
  vacía —alcance acotado en `0108`, ver Excepciones—), reserva con titular, estado, vencimiento y tiempo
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
  vacía la selección y cierra la ficha abierta del actor previo
  (`0108`: el panel escucha el mismo evento y cierra guardando el
  borrador); las pestañas cambian layout sin navegar
  fuera de la ruta (parche `0102` conserva el orden del corpus:
  los ordinales por proyecto no son comparables entre proyectos).
  Con el marco desactivado, la página clásica `MyWorkPage` sigue
  intacta. Conteo del focal `capability_traversal`: 108, en verde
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
prototipo desde campos servidos campo a campo (itemización en
«Excepciones» del recibo y abajo; el JSON descarga la cápsula
Rust completa); sin
Transferir ni Relevo (no existe operación de transferencia en el
contrato: liberar + reservar por el nuevo actor); el filtro
«Listas para empezar» aplica el `isReady` servido frente a los
impedimentos locales del prototipo (apagado en la captura
prístina); suelo del kit en `capsule_pre` y héroe servido
HOD-101 frente a HOD-105, ambos arriba con su coste medido por
slice y por tamaño.

### Itemización de la proyección de la cápsula y de los impedimentos

Frente al prototipo (`agWhy`/`agContext`/`reasons(t)` de
`referencia/Hodei-Boards-Studio-Montanas.html`), la proyección
visible (`StudioAgents.tsx`, `capsuleProjection`) transforma:

- `impedimentos`: códigos bloqueantes **servidos**, filtrados en
  cliente (abajo), no las frases humanas locales del prototipo
  («Fuera de la cola», «Reserva de X», «Espera a KEY», «Falta
  respuesta»).
- `criterio`: «Disponibilidad, prioridad y número. Selección
  servida por Rust.» donde el prototipo dice «Cálculo local.».
- `reserva`: mismas claves que `t.claim` del prototipo
  (`{actor, until, generation}`) con titular y vencimiento
  servidos (`until` en epoch ms desde el lease servido); `null`
  si libre o liberada aunque exista registro.
- `evidencias`: `[{text, estado}]` con `estado` en
  {Pendiente, Aceptada, Revisar vigencia} donde el prototipo
  pinta `[{text, rev, accepted}]`: se descarta `rev`, el
  booleano pasa a estado derivado y aparece el tercer estado
  desde la vigencia servida.
- `revision`: hash de revisión servido frente al contador
  numérico `t.rev`; `id`: ordinal servido solo si la tarea lo
  expone; `prioridad`: capitalizada servida o `null`;
  `dependencias`: ids servidos tal cual (el prototipo resuelve
  refs y pinta «?» si falta la tarea); `documentos`: títulos
  servidos con el id como repliegue; `proyecto`: nombre del
  proyecto activo servido.

**Impedimentos (conjunto bloqueante).** El cliente descarta del
informe de elegibilidad los códigos no bloqueantes
(`dependencies-resolved`, `local-profile-unverified`,
`no-confirmed-reservation`, `held-by-you`, `reservation-released`,
`lease-expired`, `status-not-initial`, `authorized`) y muestra
solo el resto, unidos por « · ». Consecuencia: una tarea En curso
lleva `status-not-initial` —no es elegible como siguiente por el
motor— pero ese código cuenta como no bloqueante, así que el
panel puede mostrar «Sin impedimentos bloqueantes» con Reservar
activo: es **reclamable** por el endpoint de claims, no
«siguiente sin más». El parche `0108` acota la línea verde a ese
alcance («bloqueantes»); `canReserve` usa el mismo conjunto.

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
  seleccionadas («Acciones · 5») y la ficha de HOD-101 abierta,
  cambiar el actor del rail a Ane deja solo sus tres tarjetas
  (HOD-102, HOD-106, HOD-109), la selección vacía y el panel de
  detalle **cerrado** (antes abierto con el título de HOD-101;
  corrección goldfish 4, parche `0108`); volver a Ilargia repone
  las cinco.
- `arrastre_cruzado_mine` (corrección goldfish 5): arrastre real
  de ND-101 (NextDraw) al carril «En curso» con eventos
  dragstart/dragover/drop. El cliente del proyecto activo (HOD)
  responde «Task ND-101 not found while reordering» en la alerta
  del tablero, el pool no cambia y el árbol completo del
  workspace (fichero propietario incluido) queda byte a byte sin
  cambios: rechazo visible, sin escritura cruzada silenciosa.
- `panel_coordinacion`: héroe servido HOD-101, selector en
  HOD-101, «Sin impedimentos bloqueantes», «Reserva · Libre»,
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
de foco no asertada, perfil hosted gated en navegador —sin
recorrido de navegador hosted; la rama hosted de
`/api/work/next` queda cubierta por el focal HTTP persistido
`work-next-hosted.txt` y el resto por `hosted_claims`—, modo de
un solo proyecto, transferencia de reserva inexistente en el
contrato, corrección independiente pendiente).

## Trazabilidad del binario (corrección goldfish 7)

La corrida anterior registraba `revision 1dd465a…-dirty` frente a
un HEAD `4aca05f` y `build_once_receipt: NOT_FOUND`. Esta corrida
se ha hecho con el binario limpio de `scripts/build_once.py`
(árbol limpio, `CARGO_BUILD_JOBS=2`, target dedicado propio):

- `binario.version_line`: `hodei-boards 0.1.0 (revision
  8fdb5648d998, profile release)` —sin `-dirty`—.
- `binario.build_once_artifact_matches: true`, con
  `build_once_source_sha` = `8fdb5648d99899a1a9c0d4ce57491ae5eeafc873`
  (el HEAD de código de esta corrección: parches `0108`, focal
  hosted y recorridos ya commiteados) y SHA-256 del artefacto
  `7af5e075…14ca8` (copia propia en temporal para el arnés).
- Equivalencia con el HEAD final: tras ese SHA solo cambian el
  propio runner (`hdb324_receipt.py`), esta evidencia y los
  focales de verificación; el Rust de producto y el bundle son
  idénticos a los del binario (mismos hashes de bundle en el
  recibo: JS `66aa2cde…0a03aa`). El recibo no puede llevar el
  SHA del commit de evidencia que lo contiene sin un segundo
  build en cadena; queda declarado así en vez de fingir la
  igualdad.

**Qué cambió al regenerar (sin convertir ningún FAIL en PASS).**
El veredicto de producto sigue **FAIL** en los seis casos y el
suelo del kit se reproduce idéntico (1,104 % / 1,044 % / 0).
`mine` queda byte a métrica idéntico en los tres tamaños (mismos
píxeles, mismos slices). En `agents` el único cambio atribuible
es el texto acotado del parche `0108`: el slice `motivo` pasa de
0 a 486 px en los tres tamaños (el renglón verde «Sin
impedimentos bloqueantes» rasteriza distinto que el corto
«Sin impedimentos» del prototipo), con rects sin cambio (borde
máx. sigue en 1 px). Totales: 1440×900 24 835 → 25 224 px
(2,288 % → 2,324 %); 1280×720 16 469 → 16 865 (2,187 % →
2,239 %); 390×844 5 261 → 5 747 (1,598 % → 1,746 %). La
diferencia neta no es exactamente +486 en escritorio porque
`capsule_pre` varió −97/−90 px entre corridas con el mismo
contenido (raster mono ya medido en el suelo); en 390 no varió y
el delta es exactamente +486. El héroe sigue siendo HOD-101
servido frente a HOD-105 del prototipo: el FAIL de `agents` se
mantiene por suelo + dato, no se persigue el numérico.

## Cómo reproducir

```sh
python3 scripts/rebuild_web_bundle.py --oracle <lab/backlog-md-oracle> --write-assets --out-manifest crates/hodei-boards/assets/web/manifest.json  # all_match: true, patches_count: 108
cargo test -j2 -p hodei-boards --test work_next_http
cargo test -j2 -p hodei-boards --test hosted_claims work_next_hosted
cargo test -j2 -p hodei-boards --test capability_traversal s24
CARGO_BUILD_JOBS=2 python3 scripts/build_once.py  # árbol limpio; escribe target/hdb279-receipt.json
HDB324_KIT=<kit R9> python3 compat/runner/hdb324_receipt.py --binary <copia temporal del binario build_once>
python3 compat/runner/hdb324_receipt.py --self-test
python3 compat/runner/hdb324_receipt.py --verify compat/evidence/hdb-324/receipt.json  # comprueba el recibo
```
