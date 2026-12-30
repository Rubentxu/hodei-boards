# HDB-326 — R9-14 Decisiones, origen y sustitución (evidencia)

Página **Decisiones** del marco Studio sobre la copia `workspace`
de laboratorio, servida por el binario Rust, con el ciclo completo
de revisión de decisiones: índice con estado destacado, cuerpo por
secciones, tareas vinculadas, aceptar/rechazar/reabrir/sustituir y
recorrido de procedencia. Sin tienda paralela: todo viaja por
`PUT /api/decisions/{id}` sobre el `DecisionStore` existente
(parches web `0115`–`0127`; el almacén ya admitía `status` +
`supersededBy` + `resolutionReason` y ya rechazaba los ciclos de
sustitución con 400 sin escribir). La corrección goldfish de
HDB-326 añade a ese contrato la cerca concurrente de documentos
(HDB-322) y los textos honestos del dictamen; la evidencia de
abajo es la re-medición con esa corrección encima.

## Superficie entregada

- **Índice de decisiones** con buscador, filtro por estado
  configurado («Todos» por defecto), «Solo archivo» y conteo;
  cada fila muestra código (`HOD-ADR-N`), estado en español para
  los cuatro valores estándar y título.
- **Lector** con píldora de código, estado destacado (verde en
  aceptada), fecha servida, acciones Markdown/Editar/Archivar,
  título, fila de revisión según el estado (Aceptar/Rechazar en
  propuesta, «Sustituir por otra decisión» en aceptada, «Reabrir
  propuesta» en el resto) y cuerpo por secciones servidas
  (Contexto, Decisión, Consecuencias y Alternativas si existe).
- **Procedencia** en «Relaciones · N (corpus visible)»: el título
  declara el alcance del conteo; tareas enlazadas
  (`documentation`), sustituciones directas en ambos sentidos
  («Sustituida por …» sigue el puntero `supersededBy`; «Sustituye
  a …» se deriva del corpus visible y del archivo), origen
  registrado (pregunta promovida o movimiento entre proyectos,
  solo si el registro lo trae) y la razón de resolución vigente.
  Si la sucesora nombrada por el puntero servido queda fuera del
  corpus visible, su fila lo dice («fuera del corpus visible») en
  vez de fingir totalidad.
- **Panel de revisión** (sustituir): transición
  «Aceptada → Sustituida», selector de sustituta con el estado de
  cada candidata, aviso con la regla real («Basta otra decisión
  activa distinta de esta.») sin candidatas y motivo obligatorio;
  el botón de confirmar queda deshabilitado sin candidatas. Cada
  confirmación se relee y se contrasta (estado, enlace y razón)
  antes de darla por buena; un rechazo real del servidor (el
  ciclo 400, el conflicto concurrente 409) se muestra en el panel
  sin cierre ni aviso de éxito. Al abrir el panel, el foco cae en
  la nota (auto-foco restaurado, asertado en el arnés).
- **Cerca concurrente** (corrección goldfish): el servidor sirve
  `revision` (SHA-256 del fichero de la decisión) en lecturas y
  respuestas de escritura; todo PUT desde esta página (revisión,
  sustitución y editor por secciones) envía siempre la revisión
  servida capturada al abrir el panel y se niega fail-closed si
  falta. Ante desajuste, el almacén responde 409 sin escribir
  (revalidado bajo lock, como en documentos): un cambio
  concurrente entre abrir y confirmar se pierde en silencio ya no
  — se ve el 409, el texto concurrente queda intacto y el del
  panel se conserva para refrescar y reintentar.
- **Candidatas a sustituir**: todas las decisiones activas excepto
  la propia. El prototipo las limita a las aceptadas; con esa
  regla un ciclo de sustitución sería inalcanzable desde la
  interfaz (toda antecesora ya está sustituida) y la negativa del
  servidor no podría ejercitarse. El almacén admite cualquier
  sustituta activa y rechaza archivadas, auto-sustituciones y
  ciclos.
- **Editor por secciones** (título + Contexto/Decisión/
  Consecuencias/Alternativas) y alta de decisión nueva por el
  mismo panel; un cambio de contenido en una decisión aceptada
  vuelve a propuesta por el motor Rust, como avisa el panel.
- Con el marco Studio apagado se renderiza el registro clásico
  (`DecisionLog`/`DecisionDetail`), sin raíz Studio.

## Tabla visual (Visual.csv R9-14, 6 filas)

Regiones entregadas: recorte de contenido `x=[234,W)` escritorio /
`x=[0,W)` móvil, `y=[0,H)`. Veredicto de integridad del arnés:
**PASS**; veredicto de producto: **FAIL** solo por el exceso
numérico de dos filas, descompuesto por elemento en
`element_slices` y acotado en las excepciones del recibo. Bordes
(≤4 px escritorio, ≤6 px móvil) y colores planos cumplen en las
seis filas; el suelo del kit medido sin candidato es 0 px en las
seis (mismo Chromium local).

| Caso | % >32 RGB | Sobre el 1 % | Borde máx. | Plano máx. | Veredicto |
| --- | --- | --- | --- | --- | --- |
| adr 1440×900 | 1,024 % | +259 px | 4,0 / 4 px | 0 | DIFERENCIA |
| sustituir 1440×900 | 1,331 % | +3 595 px | 0,0 / 4 px | 0 | DIFERENCIA |
| adr 1280×720 | 1,504 % | +3 798,8 px | 4,0 / 4 px | 0 | DIFERENCIA |
| sustituir 1280×720 | 1,679 % | +5 110,8 px | 0,0 / 4 px | 0 | DIFERENCIA |
| adr 390×844 | 3,22 % | +7 307,4 px | 3 / 6 px | 0 | DIFERENCIA |
| sustituir 390×844 | 1,942 % | +3 099,4 px | 2 / 6 px | 0 | DIFERENCIA |

El FAIL se mantiene en las seis filas y ninguna excepción lo
convierte en PASS. La re-medición con la corrección `0127`
degrada las filas que antes cumplían el 1 % por los textos
honestos que manda el dictamen (el aviso sin candidatas ya no es
el del prototipo: 1 578 px en su slice más el interior atribuido
al panel; el sufijo «(corpus visible)» del título de relaciones:
de 45 a 630 px en adr-1440/1280; el anillo del auto-foco en la
nota), descompuesto por slice en el recibo. En adr-1280 el
exceso es deriva de layout y AA, no solo dato: `decision_1`
(2 967 px) es sobre todo el título idéntico desplazado −3,03 px
(línea de código 792 + título 2 175), `relacion_1`/`cuerpo`
(1 954+1 579) son glifos idénticos con distinto raster por origen
fraccional, y solo la fila DOC ausente (1 333 px) es dato. En
adr-390, `relation_2` aporta 0 px (fuera del viewport) y la fecha
0 (oculta en móvil): los 10 599 px son cuerpo 3 741 +
`decision_1` 2 265 + toolbar ≈1 893 con deriva sistemática de
+2,0 px; aun sin todo el dato declarado, ambas filas seguirían
sobre el 1 %.

Sin controles ausentes salvo `relation_2` (la fila del documento
HOD-DOC-1 del prototipo; el modelo Rust no tiene relación
decisión→documento, ver excepciones) y sin recortados dentro de
la región (inventario por caso en el recibo).

## Recorridos reales (navegador contra el binario Rust)

Los diez recorridos pasan y cada mutación se contrasta por tres
vías (respuesta PUT, `decision view` por CLI y relectura API) más
reapertura recargando la página; el diff de árbol prueba que solo
cambió el fichero decidido:

1. `indice_y_lectura`: índice con 4 decisiones (semilla + 3
   creadas por CLI en la copia), código `HOD-ADR-1`, estado
   «Aceptada», `Relaciones · 1 (corpus visible)`, selección por
   fila, búsqueda y filtro por estado con restauración.
2. `aceptar_con_motivo`: propuesta → Aceptada con motivo (el
   foco cae en la nota al abrir el panel, asertado); CLI/API/
   reapertura contrastan estado y razón; el diff toca solo su
   fichero.
3. `rechazar_con_motivo`: propuesta → Rechazada, triple contraste.
4. `reabrir_tras_rechazo`: Rechazada → Propuesta con motivo y
   `supersededBy` vacío.
5. `sustituir_y_procedencia`: la decisión semilla aceptada se
   sustituye por la candidata aceptada; la semilla muestra
   «Sustituida por …», la candidata muestra el inverso
   «Sustituye a …» (derivado en la UI; la CLI solo lleva el
   puntero hacia delante, `Superseded by:` y cadena), y la fila
   persiste tras recargar.
6. `ciclo_no_confirmado`: primero la candidata se sustituye por
   la aceptada; después se intenta sustituir la aceptada por la
   semilla cerrando el ciclo: el panel muestra el error real 400
   («…cycle…»), no hay aviso de éxito, el árbol queda idéntico y
   el estado se conserva tras recargar.
7. `cancelar_sin_escritura`: abrir reabrir y cerrar sin confirmar
   no escribe nada.
8. `concurrente_409` (corrección goldfish): con el panel de
   aceptación abierto y la nota escrita, una edición concurrente
   por API directa (PUT legacy, sin cerca) rechaza la decisión;
   al confirmar en el panel, este muestra el 409 real («changed
   concurrently»), sigue abierto con la nota del panel intacta,
   sin aviso de éxito y sin escribir un byte tras la edición
   concurrente, cuyo texto queda contrastado por CLI/API.
9. `movil_lectura`: a 390×844 sin desbordamiento horizontal.
10. `clasico_renderiza`: con el marco apagado se ve el registro
    clásico y ninguna raíz Studio.

## Negativos ejecutados

- **Ciclo de sustitución (UI + API).** En el recorrido 6 la UI
  muestra el 400 real del servidor sin éxito falso. En
  `negatives_api` del recibo, sobre registros creados por API:
  cadena A→B→C confirmada, cierre C→A rechazado con 400 que
  nombra el ciclo y directorio `decisions/` byte a byte idéntico
  antes/después; auto-sustitución y sustituta desconocida también
  400 sin escribir.
- **Actor sin permiso (gated).** Focal Rust
  `escapes::ac2_readonly_decision_review_denied_hosted_hdb326`
  (salida en `decisions-hosted.txt`), sobre el router real con la
  política de pruebas: un principal con lectura (`ReadDecision`)
  y sin `WriteDecision` conserva el GET 200 y recibe **403
  Forbidden** —la denegación real de la puerta de ruta
  `WriteDecision`— en cada PUT de revisión (aceptar, rechazar,
  sustituir), con los bytes del fichero idénticos; un principal
  sin acceso a la decisión recibe el mismo 403, y un PUT sobre la
  inexistente `decision-9999` recibe el mismo 403 y el mismo
  cuerpo que sobre una existente sin permiso (sin oráculo de
  existencia, sin crear fichero). La cerca `expectedRevision` se
  evalúa tras esa puerta, dentro del almacén, para quien tiene
  permiso: el 403 no cambia. La rama 404 del handler
  `put_decision` (denegación por registro tras pasar la puerta de
  ruta) queda declarada en las excepciones y no la ejercita este
  focal. No hay recorrido de navegador hosted.
- **Cerca concurrente (API + focal Rust).** En `negatives_api`:
  la lectura sirve `revision`; un PUT con revisión obsoleta
  responde 409 sin escribir (directorio idéntico); el PUT con la
  revisión servida responde 200, sirve la revisión nueva y se
  contrasta por `decision view` CLI; el PUT legacy sin revisión
  sigue escribiendo (compatibilidad declarada, como en
  documentos). Focal persistido
  `crates/hodei-boards/tests/decision_revision.rs`: revisión y
  sustitución cercadas con SHA-256 antes/después, legacy
  ausente/nulo escribiendo y `expectedRevision` no textual en
  400 sin escribir.

## Excepciones propuestas (revisión independiente)

Verbatim en `exceptions` del recibo. En resumen: la fila
HOD-DOC-1 (dato: sin campo de relación a documentos en el modelo),
la fecha servida frente a «v1» (dato: sin contador de revisiones;
la revisión SHA sí se sirve desde la corrección como cerca, pero
el lector no la pinta en su lugar; en móvil la fecha se oculta
como la revisión en HDB-322 para no alterar el salto de botones),
las etiquetas de estado en español (presentación; API/CLI
conservan los valores configurados), el cuerpo por secciones del
modelo, el residuo numérico de las seis filas descompuesto por
slices distinguiendo dato, deriva de layout (+2,0 px en móvil,
título desplazado −3,03 px en adr-1280) y AA por origen
fraccional —con el coste re-medido de los textos honestos de la
corrección `0127`—, el editor por secciones frente al markdown
libre del prototipo (ahora también cercado fail-closed), la
procedencia sin diario por actor (solo razón vigente + cadena;
conteo con alcance declarado y sucesora fuera del corpus
nombrada como tal), el título del panel fuera del alcance de
bordes (glifo 1 frente a 4 de la semilla, dw=5 medido) y el
alcance exacto del sin-permiso hosted descrito arriba, incluido
el mismo 403 sin oráculo para `decision-9999`.

## NOT_RUN

- Lector de pantalla real (sin lector en el arnés); roles,
  `aria-label` y foco sí se ejercitan por DOM (el foco al abrir
  el panel cae en la nota, asertado).
- Pintura del anillo de foco (su anillo no se aserta en píxeles).
- Navegador hosted gated (cubierto en el router por el focal
  citado, no por recorrido de navegador).
- Modo de un solo proyecto sin workspace (misma maqueta; la
  evidencia es sobre la copia workspace de laboratorio).
- Corrección independiente del cotejo (esta es la primera
  evidencia de R9-14).

## Riesgos

- Esta página siempre cerca su PUT (revisión servida obligatoria
  fail-closed; el concurrente responde 409 visible sin escribir
  y conserva el borrador). El PUT legacy sin `expectedRevision`
  por API directa sigue escribiendo, como en documentos
  (compatibilidad declarada): la CLI, el MCP y las páginas
  clásicas de decisiones no lo cercan, fuera del alcance del
  panel R9-14, y dos escrituras legacy concurrentes se aplican
  en orden sin 409.
- Con estados personalizados sin los estándar, la página envía la
  clave estándar si no hay equivalente configurado y el servidor
  la rechaza mostrando el error real en el panel.
- El enlace inverso se deriva del corpus visible y del archivo,
  y el título declara ese alcance («corpus visible»): una
  sucesora fuera del alcance autorizado se nombra en su fila
  como fuera del corpus visible en vez de omitirse en silencio.

## Reejecución

```sh
# Recibo completo (binario build-once del HEAD en el target dedicado):
CARGO_TARGET_DIR=/var/mnt/DiscoChino2-fast/cargo-targets-hdb326 \
  python3 compat/runner/hdb326_receipt.py
# Solo verificación del recibo / autoprueba offline:
python3 compat/runner/hdb326_receipt.py --verify compat/evidence/hdb-326/receipt.json
python3 compat/runner/hdb326_receipt.py --self-test
# Focales persistidos:
CARGO_TARGET_DIR=/var/mnt/DiscoChino2-fast/cargo-targets-hdb326 \
  CARGO_BUILD_JOBS=2 cargo test -p hodei-boards --test decision_revision
CARGO_TARGET_DIR=/var/mnt/DiscoChino2-fast/cargo-targets-hdb326 \
  CARGO_BUILD_JOBS=2 cargo test -p hodei-boards --test hosted_isolation \
  ac2_readonly_decision_review_denied_hosted_hdb326
CARGO_TARGET_DIR=/var/mnt/DiscoChino2-fast/cargo-targets-hdb326 \
  CARGO_BUILD_JOBS=2 cargo test -p hodei-boards --test capability_traversal \
  s24_studio_continuity_52_catalog_and_negative_controls -- --exact
```

## Artefactos

`receipt.json` (recibo firmado por contenido), `reference-manifest.json`
(verificación SHA-256 del kit R9), seis capturas del candidato
(`adr-*`, `sustituir-*`), `decisions-hosted.txt` y
`capability-traversal.txt` (salidas de los focales Rust).
