# HDB-329 — Centro de ejecuciones Studio y evidencia R9-22

La ruta Estudio `execution` deja de ser la vista declarada
(`StudioDeclaredView`) y pasa a ser una página real servida por
Rust: el centro de ejecuciones sobre el outbox INT-01 existente
(`crates/hodei-boards/src/task_execution.rs`), sin tienda
paralela, sin cambio de contrato ni de licencia de Fabric. La
superficie pública es `/api/executions*` (perfil local; en el
gate hospedado responde 404 uniforme con auditoría):

- `GET /api/executions` — solicitudes emitidas (identidad
  determinista de la revisión vigente de cada criterio más las
  filas pendientes del outbox), cada una con solicitud, estado
  (`pending`/`unknown-result`/`admitted`/`rejected`), historial
  de recibos con veredicto, intentos y conteos del ejecutor del
  proceso; más la disponibilidad Fabric medida sin inventar
  (`enabled`, `endpointConfigured`, `wireTransport`,
  `simulation`, `cursor: null`, `publication: null`).
- `POST /api/executions/issue` — emite la solicitud
  determinista de un criterio; reemitir el mismo enlace
  selecciona la misma identidad (`replayed`, sin duplicar).
- `POST /api/executions/deliver` — entrega al ejecutor de
  referencia del proceso servidor, con pérdida de respuesta
  simulable (`loseResponse`): el intento queda registrado y el
  estado es `unknown-result` hasta reconciliar.
- `POST /api/executions/reconcile` — consulta primero recibos
  almacenados y lookup del consumidor; solo una consulta
  negativa declarada permite reemitir una vez
  (`reemitted: true`), con recibos únicos por secuencia.
- `GET /api/executions/{requestId}?taskId=` — lectura de una
  solicitud y su proyección.

En la UI, cada tarjeta enlaza al criterio en la
pestaña Expediente de la ficha (HDB-320, canal
`expediente=true` análogo al `needsFeedback` de HDB-319), y el
resultado del ejecutor de referencia se etiqueta siempre como
simulación: nunca como publicación de Fabric y nunca como
acreditación del criterio. Sin proveedor configurado, el centro
declara la indisponibilidad en la píldora, en la línea de cada
tarjeta y en el aviso posterior a cada acción. Ningún éxito se
anuncia sin corroborar la respuesta contra la proyección
releída del registro.

La recepción de la cita R9-22 en las matrices del kit validado
(`../matrices/Visual.csv`, `../matrices/Recorridos.csv`) son las
seis filas `execution-*.png` (3 tamaños) y `expediente-*.png`
(3 tamaños). La hoja del Expediente ya fue entregada en HDB-320
(R9-11); en esta tarea es el destino del enlace desde la
ejecución, con la misma región y el completado de semilla
declarado de aquella evidencia.

## Reproducir

```bash
CARGO_TARGET_DIR=/ruta/a/target-dedicado CARGO_BUILD_JOBS=2 \
  cargo build --release -p hodei-boards -j2
python3 compat/runner/hdb329_receipt.py \
  --kit /ruta/al/kit-R9 --binary /ruta/a/target-dedicado/release/hodei-boards
python3 compat/runner/hdb329_receipt.py --verify compat/evidence/hdb-329/receipt.json
python3 compat/runner/hdb329_receipt.py --self-test
```

El bundle web se reconstruye desde el checkout del oráculo con
`scripts/rebuild_web_bundle.py --oracle <checkout> --write-assets`
(serie de 147 parches, `all_match: true`; el corrector añade el
`0146` de la línea del journal y el `0147` que la mueve al estado
vacío del registro). Los focales Rust se corrieron con `-j2`: el
`executions_api` (con el focal del gate hospedado in-process) dejó
su salida en `hosted-gate.txt`; el `capability_traversal` s24 se
re-ejecutó en verde en la corrección (manifiesto a 147 parches) y
su salida íntegra previa sigue en `capability-traversal.txt`.

## Veredictos (separados)

- **Integridad del arnés: PASS** — referencias del kit por SHA,
  semilla/CLI, determinismo run1/run2, recorridos ejecutados,
  negativos detectados y árbol de laboratorio acotado.
- **Veredicto de producto: FAIL acotado al visual.** Cuatro de
  los seis casos R9-22 quedan dentro de la tolerancia numérica
  (REQUIERE_REVISION) y los seis cumplen bordes (≤3 px) y
  colores planos (0). `execution` a 1280×720 (1,339 %) y a
  390×844 (3,426 %) superan el 1 % de píxeles; a 1440×900 queda
  en 0,908 % (PASS). La tabla cita la **corrida persistida
  (run2)** de este recibo: las PNG `execution-*` y
  `expediente-*` guardadas en esta evidencia son la corrida 2.
  (Corrección de procedencia: la tabla anterior citaba la
  corrida 1 —2468/2468/2466 px = 0,280/0,350/0,749 % en
  expediente— sobre las PNG persistidas de la corrida 2
  —2479/2479/2477 px = 0,281/0,351/0,753 %—; el PASS no cambiaba
  en ningún caso. En esta corrida corregida, las persistidas
  run2 de expediente miden 2547/2547/2545 px.) Ningún FAIL se
  convierte en PASS: los dos DIFERENCIA se mantienen
  recomputados con el corrector aplicado.

Atribución completa del exceso en `execution` (sustituye a la
fórmula incompleta «solo raster de selects en rects
coincidentes»):

- **Etiqueta del criterio.** El producto pinta «Criterio» donde
  el prototipo pinta «Criterio · r1» en los tres tamaños. Cuesta
  316 px en banda a 1440 y 1280 y 249 px a 390 (recuento al
  umbral 32 sobre la banda de 24 px encima de `criterion_select`,
  estable en bandas de 24-36 px; el recibo lo recalcula de sus
  capturas run1 en `exceptions`). En la evidencia previa al
  corrector, el exceso a 1280 sobre el presupuesto del 1 % era
  de solo 353 px (7884 frente a 7531 px), así que la etiqueta
  pesaba en el vuelco a DIFERENCIA; con la línea del corrector
  el exceso a 1280 es de 2551 px y la etiqueta suma 316 px a un
  vuelco que sin ella persistiría por 2235 px.
- **Deriva fina de rects.** A escritorio, ambos selects pierden
  1 px de ancho (dw −1,0 a 1440 y 1280) y el bloque se desplaza
  0,39 px desde `task_select`; a 390, todo desde
  `criterion_select` baja 1,22 px (landmarks de run1 en el
  recibo). Los textos de los selects **sí coinciden** entre
  prototipo y candidato (verificado por OCR sobre los recortes
  de las capturas persistidas: «HOD-101 - Validar el destino de
  cada propuesta» y «1- Confirmar el resultado al reabrir» en
  ambas): el exceso dentro de los rects es raster de glifos del
  widget nativo, no contenido distinto.
- **Línea honesta del corrector (0146/0147).** La línea del
  journal en el estado vacío del registro cuesta +2198 px a
  1440 (0,706 % → 0,908 %, sigue PASS), +2198 px a 1280
  (1,047 % → 1,339 %, el FAIL se mantiene) y +2154 px a 390
  (2,771 % → 3,426 %, el FAIL se mantiene), recomputados en
  esta corrida. Medido antes: con la línea siempre bajo
  «Registro de entregas», el delta a 1440 era de +5159 px y el
  caso volcaba a DIFERENCIA (1,181 %); por eso la línea vive en
  el estado vacío —la alternativa sancionada por el dictamen—
  y bajo el título solo cuando hay solicitudes en el registro.

| Estado | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| execution | 0,908 % (9860 px) PASS | 1,339 % (10082 px) DIFERENCIA | 3,426 % (11276 px) DIFERENCIA |
| expediente (hoja) | 0,289 % (2547 px) PASS | 0,361 % (2547 px) PASS | 0,773 % (2545 px) PASS |

Bordes máximos: execution 3,0 px (tolerancia 4/6), expediente
0,0 px. Planos: 0 en los seis. Slices con suma y resto que
cuadran en los seis casos (identidad del arnés).

## Recorridos reales (navegador contra el binario Rust)

Actor Ilargia sobre la copia de laboratorio del workspace,
servidor `browser` propio del arnés:

1. **Emitir, perder y reconciliar (mismo proceso)** — emitir
   HOD-101 criterio 1 desde la UI; «Simular respuesta perdida»
   deja la tarjeta en «Resultado desconocido» con 1 intento y
   0 recibos (el intento quedó registrado); «Reconciliar
   respuesta» recupera los recibos por consulta **sin
   reemisión** (intentos sin cambio, un solo efecto en el
   proceso). La línea de ejecución muestra
   `run:reference:…` etiquetada como simulación y la línea
   Fabric declara la indisponibilidad; ningún texto afirma una
   publicación. Contraste CLI campo a campo (`task execution
   state`): mismo `requestId`, estado `admitted`, 1 intento,
   mismos recibos y mismo `runRef`.
2. **Perder, reiniciar y reconciliar** — emitir el criterio 2,
   perder la respuesta, y **detener solo el proceso servidor
   del arnés** (Popen propio, cwd probado) arrancando uno
   fresco sobre el mismo workspace y journal. La solicitud
   reaparece con la **misma identidad** y el mismo intento
   durable en «Resultado desconocido»; reconciliar consulta
   primero (negativo en el proceso fresco) y reemite **una vez
   declarada** («reemisión declarada» en el aviso), con 2
   recibos únicos (secuencias 1 y 2). Un reintento posterior
   devuelve duplicados sin crear recibos nuevos. El fichero de
   HOD-101 permanece byte-idéntico (SHA antes/después).
3. **Sin proveedor, sin publicación falsa** — la píldora declara
   la simulación, la línea Fabric declara la indisponibilidad
   y la API responde `enabled: false` con la causa medida (este
   build no incluye `fabric-wire` y no hay endpoint). La
   comparación de cursor/publicación con Fabric real queda
   NOT_RUN con causa; no se finge ninguna comparación.
4. **Enlace al Expediente y vuelta** — desde la tarjeta se abre
   la ficha en su pestaña Expediente (el criterio aparece en
   «Por verificar») y se vuelve al centro con la solicitud
   intacta.
5. **Solicitud superada sigue en el journal (corrector,
   0146/0147)** — tras admitir el criterio 2 de HOD-101 en el
   recorrido 2, se edita ese criterio en la copia de laboratorio
   (la revisión de la tarea cambia): al recargar el centro, la
   solicitud superada **desaparece del registro** (la lista
   muestra la identidad de la revisión vigente más las
   pendientes) y, en su lugar, el estado vacío declara la línea
   honesta «Las solicitudes de revisiones anteriores ya
   entregadas permanecen en el journal; consúltalas por CLI con
   su requestId» (con solicitudes en el registro, la misma línea
   va bajo «Registro de entregas»; el `requestId` ya era visible
   en cada tarjeta, en su línea de solicitud). La solicitud
   superada sigue resolviendo por ID (GET 200, misma identidad)
   y por CLI (`task execution state`: `admitted`, mismos
   recibos). El fichero de la copia se restaura byte a byte y el
   diff de árbol sigue mostrando solo el journal operacional.

## Negativos ejecutados

API: emitir sin actor (400), tarea inexistente (404), entregar
y reconciliar un `requestId` desconocido (404), entregar una
solicitud de otra tarea (409) y disponibilidad Fabric honesta;
el fichero objetivo no cambia. El focal Rust
(`executions_api`) cubre además el replay idempotente al
reemitir, la entrega duplicada tras éxito (duplicados sin
nuevos recibos) y el reinicio con harness fresco. El diff de
árbol del laboratorio prueba que **solo cambió**
`project-hod/.hodei-boards/operational-state/execution.db`;
todo el corpus `backlog/` quedó byte-idéntico.

**Gate hospedado (focal in-process, corrector).** Con el gate
compuesto sobre el router local (patrón oneshot de la suite
hospedada; salida persistida en `hosted-gate.txt`), las 5 rutas
de ejecuciones (`GET /api/executions`, `GET
/api/executions/{requestId}?taskId=`, `POST /api/executions/issue`,
`…/deliver`, `…/reconcile`) no mutan el journal (SHA-256 del árbol
`.hodei-boards` antes/después idénticos, con un journal sembrado
no vacío): sin credenciales, 401 uniforme «unauthorized» del
middleware del gate antes de cualquier handler; autenticado sin
permisos (otro tenant), 404 uniforme «Not Found» en las 5;
autenticado con permisos de lectura y escritura, 404 uniforme
`{"error":"Task not found"}` en las 5 (la puerta del handler: la
superficie es del perfil local y no expone el journal). Exacto:
con `HODEI_BOARDS_HOSTED_MODE=1` el binario local ni arranca
(fail-closed en el arranque), así que esto **no** es cobertura
HTTP ejecutada sobre el binario: es cobertura in-process, y así
se declara. El focal `executions_api` completo (los dos
recorridos locales más este) quedó en verde con `-j2`.

## Excepciones (resumen; texto completo en `receipt.json`)

- **Regiones:** execution en el recorte de contenido; expediente
  en la hoja de la ficha (fondo R9-01 fuera por construcción).
- **Execution 1280×720 y 390×844:** exceso de píxeles por raster
  de glifos de los `select` nativos, la etiqueta «Criterio» sin
  el «· r1» del prototipo y la deriva fina de rects (a 390, todo
  desde `criterion_select` baja 1,22 px; en escritorio, los
  selects pierden 1 px de ancho), más la píldora de proveedor
  honesta y la línea del journal del corrector (0146/0147, con
  su delta declarado en «Veredictos»). Los textos de los selects
  coinciden (OCR). Bordes y planos en tolerancia; ningún control
  ausente o recortado. El texto completo, con los recuentos
  derivados de run1, está en `exceptions` del recibo.
- **Simulación ≠ publicación:** la ruta de referencia es una
  simulación determinista etiquetada como tal; sin proveedor
  no hay cursor ni publicación que comparar, y reconciliar
  solo reemite tras consulta negativa declarada.

## NOT_RUN

- Fabric real (sin `fabric-wire` ni endpoint en este entorno):
  comparación de cursor y publicación no ejecutable; se ejercita
  la indisponibilidad honesta.
- Lector de pantalla real y pintura del anillo de foco en
  píxeles (roles, foco y teclado ejercitados por DOM).
- Centro en perfil hospedado: recorrido de navegador hospedado
  no ejecutado. Hay focal in-process del gate (ver «Negativos
  ejecutados» y `hosted-gate.txt`): sin credenciales 401, sin
  permisos 404 «Not Found», con permisos 404 «Task not found»,
  journal intacto. No es cobertura HTTP sobre el binario (con
  `HODEI_BOARDS_HOSTED_MODE=1` el binario local ni arranca).
- Adjuntar evidencia automáticamente desde la tarjeta: no
  existe como escritura del centro (un recibo no acredita el
  criterio); la gestión vive en el Expediente.
- Corrección independiente (primera evidencia de R9-22).

## Riesgos

- El ejecutor de referencia vive en el proceso servidor: sus
  efectos son por proceso (declarado `perProcess`, como cada
  invocación CLI); los recibos son durables y únicos. tras el
  reinicio, lo único tras el reinicio es recibos/resultados; el
  efecto simulado se repite en el proceso fresco (perProcess) —
  la unicidad probada es de recibos y resultados deterministas,
  no del efecto del ejecutor de referencia.
- Sin proveedor, ningún resultado es una publicación real: la
  etiqueta de simulación es la afirmación honesta.
- El registro lista la identidad de la revisión vigente más
  las pendientes del outbox; una solicitud ya superada y
  entregada deja de aparecer en el centro (sigue en el journal,
  legible por CLI con su `requestId`). Desde el corrector
  (0146/0147) la propia UI lo declara: la línea honesta del
  journal vive en el estado vacío del registro —y bajo
  «Registro de entregas» cuando hay solicitudes— y el
  `requestId` es visible en cada tarjeta (recorrido 5).
- El actor que emite es el actor local autodeclarado del
  perfil local, el mismo de ficha y bandeja.

