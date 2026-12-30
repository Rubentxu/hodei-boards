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
(serie de 145 parches, `all_match: true`). Los focales Rust
(`executions_api`, `capability_traversal` s24) se corrieron con
`-j2`; su salida cruda está en `capability-traversal.txt`.

## Veredictos (separados)

- **Integridad del arnés: PASS** — referencias del kit por SHA,
  semilla/CLI, determinismo run1/run2, recorridos ejecutados,
  negativos detectados y árbol de laboratorio acotado.
- **Veredicto de producto: FAIL acotado al visual.** Cuatro de
  los seis casos R9-22 quedan dentro de la tolerancia numérica
  (REQUIERE_REVISION) y los seis cumplen bordes (≤3 px) y
  colores planos (0). `execution` a 1280×720 (1,047 %) y a
  390×844 (2,771 %) superan el 1 % de píxeles por el raster de
  glifos de los widgets `select` nativos y el título del
  registro (desplazamiento subpixel medido en landmarks), con
  la píldora de proveedor honesta como coste declarado. La
  excepción está descompuesta por elemento en el recibo y en
  `exceptions` de este texto; ningún FAIL se convierte en PASS.

| Estado | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| execution | 0,706 % (7662 px) PASS | 1,047 % (7884 px) DIFERENCIA | 2,771 % (9122 px) DIFERENCIA |
| expediente (hoja) | 0,280 % (2468 px) PASS | 0,350 % (2468 px) PASS | 0,749 % (2466 px) PASS |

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

## Excepciones (resumen; texto completo en `receipt.json`)

- **Regiones:** execution en el recorte de contenido; expediente
  en la hoja de la ficha (fondo R9-01 fuera por construcción).
- **Execution 1280×720 y 390×844:** exceso de píxeles por raster
  de glifos de los `select` nativos (rects coincidentes,
  desplazamiento subpixel en landmarks) y del título del
  registro, más la píldora de proveedor honesta. Bordes y
  planos en tolerancia; ningún control ausente o recortado.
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
- Centro en perfil hospedado (404 uniforme por construcción,
  sin recorrido hospedado en esta evidencia).
- Adjuntar evidencia automáticamente desde la tarjeta: no
  existe como escritura del centro (un recibo no acredita el
  criterio); la gestión vive en el Expediente.
- Corrección independiente (primera evidencia de R9-22).

## Riesgos

- El ejecutor de referencia vive en el proceso servidor: sus
  efectos son por proceso (declarado `perProcess`, como cada
  invocación CLI); los recibos son durables y únicos.
- Sin proveedor, ningún resultado es una publicación real: la
  etiqueta de simulación es la afirmación honesta.
- El registro lista la identidad de la revisión vigente más
  las pendientes del outbox; una solicitud ya superada y
  entregada deja de aparecer en el centro (sigue en el journal,
  legible por CLI con su `requestId`).
- El actor que emite es el actor local autodeclarado del
  perfil local, el mismo de ficha y bandeja.

