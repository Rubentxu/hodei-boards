# HDB-328 — R9-20 Revisiones: bandeja de propuestas con el cambio conservado

La bandeja **Revisiones** queda servida por Rust sobre el contrato de
propuestas ya existente (`/api/tasks/changes*`, sin tienda paralela):
lista con estados derivados en vivo, comparativa
original/vigente/propuesta por campo, propuesta desde la ficha,
revisión por otro actor con toma en revisión re-ligada en el
servidor conservando al proponente original en la preview
guardada, aplicación con recibo vinculado corroborado contra
el persistido (visible, descargable y
con retorno a la ficha) o retirada conservada y legible. El
prototipo R9 es la referencia; Rust conserva la autoridad.

**Integridad del arnés: PASS. Producto: FAIL acotado** (numérico por
dato servido, descompuesto abajo; bordes y planos dentro de
tolerancia en los seis casos y los ocho recorridos en PASS).

## Contrato entregado

- **Bandeja** (`GET /api/tasks/changes`): propuestas del ámbito con
  estado derivado — pendiente, conflicto (la revisión divergió),
  aplicada, retirada, reemplazada —, título propuesto servido y
  bandera por tarea. Sin token no hay detalle: la lista es el
  índice, la lectura de revisión revalida la huella.
- **Comparativa** (`GET /api/tasks/changes/{token}/review`): por
  tarea, contenido original, propuesto y vigente, `fieldDiff`
  legible (base/actual/propuesta por campo), estado de la reserva
  (`claimChanged` sin romper la lectura), candidato preservado
  cuando existe y el último recibo de operación. La lectura nunca
  escribe.
- **Toma en revisión** (`POST .../{token}/take-review`, perfil
  local): el servidor re-liga la propuesta al actor revisor con
  token nuevo y retira el anterior, conservando al proponente
  original en la preview guardada (`previousProposerActor`,
  `previousToken`, `replacedAtUnix` en el sidecar `.proposals/`):
  la lista, la revisión y la aplicación posteriores nombran al
  proponente original (`proposerActor`) y al tomador (titular
  del binding). El guardado de la preview re-ligada y el borrado
  del token anterior no son atómicos: un corte entre ambas
  escrituras deja ambos tokens resolviendo hasta reconciliar el
  sidecar. La huella se recomputa contra el binding registrado
  y tenant/ámbito deben coincidir siempre.
  Tomar la propia propuesta es idempotente. En el perfil hospedado
  el binding verificado sigue siendo intransferible (HDB-34): la
  aplicación directa con el token del proponente por otro actor
  responde `403 PREVIEW_TOKEN_NOT_TRANSFERABLE` en ambos perfiles
  (medido por navegador y por API).
- **Retirada** (`POST /api/tasks/changes/withdraw`): conserva el
  documento con su registro (actor, instante); aplicarla después
  responde 400 sin escribir; retirarla dos veces es idempotente;
  una propuesta ya aplicada no se puede retirar.
- **Rehacer** (existente, ahora con marca): la propuesta rehecha
  marca la anterior como reemplazada por el token nuevo; el
  candidato anterior queda preservado.
- **Aplicación**: la cerca ya existente (revisión esperada +
  reserva vigente) rechaza en servidor con recibo `rejected`
  `TASK_CHANGED` conservando el candidato; la UI solo anuncia
  éxito con recibo pertinente (estado confirmado, `receiptId`
  `rcpt-…` y revisión resultante hexadecimal de 64) **y tras
  corroborarlo contra el recibo persistido** que devuelve la
  relectura de la revisión: si el persistido difiere del
  anunciado, descarta el anunciado y muestra el persistido o el
  error (corrector F6; un falsificado con formato válido ya no
  muestra el éxito hasta recargar). El reintento
  con el mismo token reutiliza el mismo recibo sin duplicar
  (medido: mismo `receiptId`, fichero byte-idéntico).
- **Ficha**: «Proponer cambio» (reservado en HDB-314) abre el panel
  de propuesta (título, estado y descripción propuestos) y guarda
  la previsualización real sin tocar la tarea; el éxito enlaza a
  la bandeja con la propuesta seleccionada.

## Recorridos ejecutados (navegador, copia de laboratorio)

Actores del prototipo: **Ada** propone, **Ilargia** revisa. Todo
cotejo de escritura se hizo por API, por CLI (`task view` /
`task change view`) y por reapertura tras recargar.

| Recorrido | Resultado |
| --- | --- |
| `ficha_proponer`: desde HOD-102, enviar propuesta; el fichero no cambia al enviar (SHA), la CLI muestra la propuesta y la bandeja abre con el enlace de la ficha | PASS |
| `revisar_aplicar_otro_actor`: Ilargia ve la comparativa legible y aplica; la aplicación directa ajena es 403; el recibo se muestra, la CLI y el hash del fichero igualan la revisión resultante, el recibo persiste tras recargar en Historial y «Abrir tarea» reabre la ficha con el título aplicado | PASS |
| `reintento_sin_duplicar`: segunda aplicación del mismo token; mismo recibo, fichero intacto, CLI sin cambio | PASS |
| `retirar_conservada`: Ilargia retira la propuesta de HOD-103; CLI y fichero intactos, la bandeja la conserva legible como retirada y aplicarla responde 400 sin mutar | PASS |
| `revision_obsoleta`: edición concurrente por CLI entre propuesta y revisión (HOD-104); la bandeja muestra Conflicto con el candidato visible, el servidor rechaza con `TASK_CHANGED` conservando el candidato (visible tras reabrir), el vigente es la edición concurrente y no hay aviso de éxito | PASS |
| `sin_recibo_sin_exito`: respuesta de aplicación falsificada sin `receiptId` (interceptada en el navegador); sin panel de recibo, sin texto de éxito y tarea intacta | PASS |
| `recibo_falsificado_con_formato`: respuesta falsificada con recibo de formato válido (`confirmed` + `rcpt-…` + revisión hex64) sin recibo persistido que lo corrobore; la UI descarta el éxito anunciado, no muestra panel ni el `receiptId` falsificado y la tarea queda intacta (corrector F6) | PASS |
| `nueva_propuesta_bandeja`: «Nueva propuesta» crea y selecciona la propuesta sin modificar la tarea | PASS |

Negativos API independientes (`negatives_api`, 7/7): aplicación
directa ajena 403, lectura de revisión ajena 200, lista sin actor
400, token desconocido 404, retirada 200, aplicar retirada 400 y
fichero de tarea intacto en todo el proceso.

Diff de árbol de la copia tras los recorridos: 12 rutas — las
tareas HOD-102 (aplicada) y HOD-104 (edición concurrente) y
sidecars `.proposals/` (previsualizaciones, operaciones y el
borrador conservado); ninguna otra ruta cambió.

## Visual (R9-20 a 1440×900, 1280×720 y 390×844)

Región entregada: recorte de contenido `x=[234,W)` escritorio /
`x=[0,W)` móvil, `y=[0,H)` (rail R9-02 fuera). Bordes por rects DOM
contra el prototipo renderizado localmente en el mismo Chromium;
planos por parches medianos; numérico por píxeles con diferencia
RGB máxima > 32 y `element_slices` que cuadran contra la región.

| Estado | Tamaño | % >32 | Bordes máx. | Planos máx. | Veredicto |
| --- | --- | --- | --- | --- | --- |
| review | 1440×900 | 1,536 | 2,0 px | 0 | DIFERENCIA |
| review | 1280×720 | 2,136 | 2,0 px | 0 | DIFERENCIA |
| review | 390×844 | 5,960 | 4,42 px | 0 | DIFERENCIA |
| detalle | 1440×900 | 3,174 | 0,0 px | 0 | DIFERENCIA |
| detalle | 1280×720 | 1,667 | 0,0 px | 0 | DIFERENCIA |
| detalle | 390×844 | 1,143 | 0,0 px | 0 | DIFERENCIA |

Descomposición del exceso (corrida archivada; los hashes servidos
mueven los conteos en decenas de px entre corridas):

- **review escritorio**: título, pestañas, nueva propuesta,
  cabecera, fila propuesta y acciones a **0 px con máscara**; el
  exceso con máscara vive en `tarjeta_detalle` (11165 / 10998 px:
  textos Base/Actual servidos frente a la demostración y
  abreviaturas de revisión reales reclamadas ahí por el orden de
  grupos) y `tarjeta_lista` (5359 / 4942 px: clave real HOD-101
  frente a HOD-104 y abreviatura de revisión frente a «r1», con
  el mismo título propuesto); resto 148 px. Ese cero es un
  artefacto del orden: la tarjeta exterior se atribuye primero y
  enmascara su interior. Los conteos **en crudo** (sin máscara,
  dentro de los rects del prototipo; se solapan y no suman contra
  la región) de esta corrida son: fila propuesta **2670 px** a
  1440 (2573 a 1280), acciones **1294 px** (929 aplicar + 365
  retirar) y cabecera_detalle 2658 px, todo dentro de los 11165
  px con máscara de la tarjeta. El texto de la fila propuesta y
  de las acciones es idéntico en ambos lados: ese crudo es
  **residuo de presentación propio** — la columna de valores se
  desplaza ~95 px frente al prototipo (visible en la captura) y
  la fila y ambas acciones se miden en dx=-2 px —, no dato
  servido. Publicarlo no maquilla la suma: el total y el FAIL no
  cambian.
- **review móvil**: el mismo dato (10700 + 6587 px con máscara;
  en crudo, fila propuesta 2481 px y acciones 1313 px) más un
  desplazamiento de glifos de 2–3 px en pestañas (897 px) y
  nueva propuesta (987 px), con bordes en tolerancia (4,42 ≤ 6 px).
- **detalle**: título, proponer y pestañas a **0 px**; meta
  60 px (conteo de revisión servido frente a «Revisión 1»). El
  resto con máscara (34393 / 12494 / 3703 px) se re-descompone
  por la frontera del drawer: a 1440 (x=460), **fondo atenuado
  11702 px frente a interior de ficha 22751 px** (21345 px bajo
  y=267: estado servido, fecha y banda de dependencia ausente,
  datos de la ficha R9-07; 1406 px sobre esa línea); a 1280
  (x=300), fondo 1870 px frente a interior 10684 px (9278 px
  bajo y=267); a 390, fondo 0 e interior 3763 px. La mayoría del
  resto **no** es el tablero atenuado (superficie R9-01), sino el
  interior de la propia ficha fuera de los cuatro rects medidos.
- **Suelo del rasterizador sin candidato**: el prototipo
  renderizado localmente contra la referencia del kit mide
  0,0 % en review (tres tamaños) y 0,022–0,074 % en detalle: el
  exceso no es suelo de rasterización.
- Determinismo: ambas corridas de captura (misma ruta de trabajo,
  sidecar byte-idéntico restaurado) coinciden en veredicto y
  porcentaje (Δ 0,0) en los seis casos.

Excepciones propuestas (acotadas, calculadas desde la corrida
run1 de este recibo, sin cifras fijas en el runner): dato
servido frente a texto de demostración en las tarjetas de review
y en el interior de la ficha; residuo de presentación propio en
crudo (columna de valores ~95 px y acciones en dx=-2, con sus
píxeles crudos) y residuo de glifos móvil declarados en lugar de
perseguir el cero a costa del marco; la mecánica de toma en
revisión re-ligada conservando al proponente original y la
retirada/reemplazo como contrato, no superficie. Ninguna
convierte el FAIL numérico en PASS.

## NOT_RUN y riesgos

- Lector de pantalla real (sin lector en el arnés; roles, foco y
  avisos asertados por DOM) y pintura del anillo de foco en
  píxeles (asertada por DOM, no en píxeles).
- Recorrido en perfil hospedado: la toma en revisión cruzada es
  del perfil local; el hospedado conserva la intransferibilidad
  de HDB-34 (ejercitada por focales Rust y por el negativo 403).
- Página por token `/hodei/changes`: evidenciada en HDB-34/HDB-226;
  aquí se cubre la bandeja y su retorno a la ficha.
- Riesgos declarados en el recibo: actores locales autodeclarados
  (toma cooperativa por posesión del token vigente; la preview
  re-ligada conserva al proponente original junto al tomador, y
  el guardado+borrado de la toma no es atómico), la lista expone
  tokens del ámbito local, rehacer con valores editados hace dos
  operaciones sin transacción, y la cabecera de lote muestra la
  primera tarea (la evidencia ejercita propuestas de una tarea,
  como la ficha y el prototipo).

## Reejecución

```sh
# Recibo completo (binario build-once del HEAD en el target dedicado):
CARGO_TARGET_DIR=/var/mnt/DiscoChino2-fast/cargo-targets-hdb328 \
  python3 compat/runner/hdb328_receipt.py
# Solo verificación del recibo / autoprueba offline:
python3 compat/runner/hdb328_receipt.py --verify compat/evidence/hdb-328/receipt.json
python3 compat/runner/hdb328_receipt.py --self-test
# Focal persistido:
CARGO_TARGET_DIR=/var/mnt/DiscoChino2-fast/cargo-targets-hdb328 \
  CARGO_BUILD_JOBS=2 cargo test -p hodei-boards --test capability_traversal --test task_changes --test task_changes_hosted
```

## Artefactos

`receipt.json` (recibo firmado por contenido),
`reference-manifest.json` (verificación SHA-256 del kit R9),
seis capturas del candidato (`review-*`, `detalle-*`) y
`capability-traversal.txt` (salida de los focales Rust).
