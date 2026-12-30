# HDB-320 — R9-11 Expediente: pruebas, archivos y referencias en la ficha

Veredictos separados, como en HDB-314/317/318/319:

| Veredicto | Valor | Qué exige |
| --- | --- | --- |
| Integridad del arnés | **PASS** | 138/138 referencias verificadas por SHA-256 contra `Visual.csv` (0 alteradas, 0 ausentes); semilla CLI sin discrepancias en ambas corridas (16 tareas); determinismo run1/run2 en los 3 casos (Δpct ≤ 0,017 en todos); recorridos y negativos de API ejecutados sin errores de página; aislamiento (memoria de la persona intacta, `git status` fuera de evidencia sin cambios, workdir temporal retirado). |
| Producto (numérico R9-11) | **PASS** | Las 3 regiones entregadas dentro de tolerancia en dos corridas: bordes ≤ 4 px CSS (≤ 6 en móvil; máximo medido 0,0 sobre los rects de `edge_deltas`), colores planos ±5 RGB (máximo medido 0) y ≤ 1 % de píxeles con diferencia máxima RGB > 32 (máximo medido 0,756 %). |

El `receipt.json` (con su `receipt_sha256` recomputable) lleva además
los landmarks del prototipo renderizado localmente, el manifiesto de
referencias y el volcado API+CLI del estado de expediente sembrado.
La salida del focal está en `capability-traversal.txt` (1 passed; el
conteo de parches del manifiesto pasa a 74). La ruta HTTP de
exportación de evidencia es de HDB-320 (abajo, «Superficie»).

## Regiones entregadas (AC4/AC5)

- `expediente`: la hoja ancha con la pestaña Expediente activa sobre
  HOD-101 (versión guardada, caja de resumen, Por verificar,
  Preguntas abiertas, Evidencias, Documentos y decisiones y
  Ejecuciones, como el `dossier()` del prototipo) —
  x=[W−980, W), y=[0, H) en escritorio; x=[0, W) en móvil.

| Estado | Tamaño | % >32 | Píxeles | Región (px) | Bordes máx | Planos máx |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| expediente | 1440×900 | 0,282 % | 2 491 | 882 000 | 0,0 px | 0 |
| expediente | 1280×720 | 0,353 % | 2 491 | 705 600 | 0,0 px | 0 |
| expediente | 390×844 | 0,756 % | 2 489 | 329 160 | 0,0 px | 0 |

Las cifras de la tabla son las de run2, la corrida persistida en las
PNG de este directorio y en el recibo commiteado (run1: 0,289 %,
0,361 % y 0,773 %; Δpct ≤ 0,017 en los 3 casos). La columna «Bordes
máx» cubre solo los rects presentes en
`edge_deltas` (`EXPEDIENTE_EDGE_KEYS`): los rects `meta_pill` y
`version` no forman parte de ese conjunto, así que el 0,0 no afirma
nada sobre la píldora de revisión del candidato ni sobre el ancho de
«Versión guardada · <sha256[:8]>» (200 px frente a 145 px del
prototipo en esta corrida), cuyos costes se miden en los slices
`meta` y `version`. En 390×844 el pie y sus botones quedan bajo el
borde inferior de la captura (fuera de región, ver inventario) y se
excluyen del alcance de bordes móvil: la línea de Propuestas omitida
(excepción 1) desplaza su posición en flujo. Sin controles ausentes
en ningún caso; fuera de región en 1440 solo `ejecuciones_titulo`
(tras el pie fijo), en 1280 también los titulares de preguntas,
evidencias y documentos, y en 390 además el pie — la hoja hace
scroll y nada de eso está recortado, simplemente no cae en el
viewport capturado.

### Descomposición por elemento (element_slices)

Cada píxel sobre el umbral se atribuye al primer rect del prototipo
que lo contiene, en orden de grupos; grupos + resto reconcilian
exacto con el total de la región en los 3 casos (resto medido = 336
px en los tres tamaños en run2, no atribuido a ningún rect del
prototipo: franjas entre rects, como el ensanchamiento de la píldora
y de la fila de versión más allá de sus rects). Lo medido en run2
(la corrida persistida) es lo siguiente; en run1 los slices fueron
`meta` 1 432, `version` 89 y resto 370 px (totales 2 548/2 548/2 546
px), así que la deriva run1→run2 es `meta` −14, `version` −9 y
resto −34 px, con Δpct ≤ 0,017 en los 3 casos:

- `meta` 1 418 px en los tres tamaños: la píldora «Revisión
  <sha256[:8]>» frente al «Revisión 1» del prototipo, con la franja
  de ensanchamiento y el texto «Esc conserva…» desplazado dentro de
  la fila `meta` (misma causa raíz heredada que en HDB-314/317/319;
  excepción 2).
- `caja` 587 px: el resto de la caja tras atribuir título,
  impedimento, reserva y gestión; la única línea de texto restante
  es «Pendiente · Ilargia» frente a «Por hacer · Ilargia»
  (vocabulario de estado del producto; excepción 3).
- `version` 80 px: los glifos de «Versión guardada · r1» frente a la
  huella real dentro del rect del prototipo (misma excepción 2).
- `gestionar` 68 px constantes: el render del icono sparkles dentro
  del botón ya coincidente a 0,0 px de borde.
- `pie` 2 px en escritorio; el resto de grupos, 0.

### Mismo rasterizador (kit vs prototipo local)

Renderizando el HTML del kit en este mismo Chromium, la diferencia
contra las PNG del kit dentro de la región es 0 píxeles en los tres
tamaños. La fuente Inter servida y la del prototipo son la misma
familia; el coste que queda en la región es del candidato, no del
rasterizador.

## Recorridos reales (navegador contra el binario Rust)

Todos con ratón/teclado sobre la copia de laboratorio; cada escritura
se relee por CLI (`task evidence list/export --json`,
`task view --json`, campo a campo) y en disco (SHA-256 del fichero de
tarea sin cambios por las escrituras de evidencia, SHA-256 del almacén
`.evidence/<id>.json` y diff del árbol `backlog/`). El detalle
completo de cada uno va en `journeys` del recibo.

| Recorrido | Resultado | Prueba |
| --- | --- | --- |
| `vincular_aceptar_exportar` | PASS | Adjunto en custodia creado en la copia (`prueba-expediente.txt`) → Expediente muestra «Evidencias · 0» y el slot reservado ya no existe → Gestionar → el selector de archivo ofrece solo el adjunto autorizado → criterio 1 + método + nota + archivo → aviso con el id `ev-ca291854…`; CLI: soporte `available`, `taskRevision` = revisión vigente (`5eddea80…`), productora Ilargia, artefacto = el localizador en custodia; el fichero de tarea no cambia de SHA y el diff del árbol es solo el adjunto de preparación → Aceptar criterio 1 → id `ev-5b5d5c26…`; CLI: aceptación con la misma revisión y aceptante Ilargia; la fila de evidencia lee «Aceptada» → Exportar JSON descarga `HOD-101-expediente.json` y sus `records` son idénticos a los del `task evidence export` de la CLI (2 registros). |
| `negativo_revision_obsoleta` | PASS | Tras aceptar, la CLI edita la descripción (la revisión avanza `5eddea80…` → `59672d36…` → `71bc4e58…`): la fila pasa a «Revisar vigencia», la línea de aceptación dice «Revisión anterior: no cuenta como aceptada» y el botón de aceptar reaparece. Además, un soporte realmente ejecutado por CLI (`--run true`) deriva `verified` en fresco y `stale-revision` tras el segundo avance, medido por CLI con `--require-freshness` (id `ev-a416e9eb…`). |
| `negativo_archivo_ausente` | PASS | Soporte sobre el criterio 2 con artefacto en custodia → CLI `available` → el fichero se borra de la copia → al reabrir, la hoja muestra «Archivo no encontrado: backlog/attachments/HOD-101/prueba-ausente.txt» con «Volver a comprobar» y sin ninguna ruta absoluta del servidor ni del directorio temporal en el texto de la hoja (asertado); CLI: `not-available` → se restaura el fichero y «Volver a comprobar» lo devuelve a `available` sin reescribir nada. |
| `fallback_clasico` | PASS | Sin preferencia Studio no aparece ni la raíz Studio ni la hoja (solo ausencia de Studio; sin aserción positiva de Coordination, véase «Superficie»). |

### Negativos directos de API (tras los recorridos)

| Intento | Respuesta real medida |
| --- | --- |
| Añadir soporte con `expectedTaskRevision` a cero | HTTP 409 (revisión obsoleta); no se registra nada. |
| Aceptar sin `acceptBy` | HTTP 400 («acceptBy is required…»). |
| Artefacto absoluto `/etc/passwd` | HTTP 200: el contrato guarda el localizador verbatim (nunca lo copia ni lo abre al escribir) pero el informe fresco lo deriva `not-available` sin estadísticas; el fichero de tarea no cambia. |
| Artefacto que escapa (`../fuera-del-proyecto-r9-11.txt`) | HTTP 200 con el mismo trato: almacenado, `not-available`, tarea intacta. |
| `GET /api/tasks/{id}/evidence/export` | HTTP 200 y `records` idénticos a la exportación de la CLI para la misma tarea (mismo documento `EvidenceExport`; solo puede diferir `exportedAt`). |

Es decir: el perímetro autorizado se aplica donde el contrato real
lo aplica —la hoja solo ofrece archivos clasificados por Rust como
permitidos y existentes, la apertura pasa por las rutas confinadas
existentes y un localizador fuera del perímetro nunca resuelve como
disponible—, no con un rechazo nuevo en la escritura que divergiera
de CLI/MCP (véase Riesgos).

### Completado de semilla declarado

La semilla compartida escribe `dependencies: []` para la arista
entre proyectos HOD-101 → ND-101 (medido en disco), aunque la
semilla del prototipo sí la trae. El arnés la completa por el PUT
del proyecto propietario que usa la pestaña Relaciones (HDB-318),
tras el cotejo CLI contra la semilla y antes de capturar, en ambas
copias (200, `dependencies: ["ND-101"]`, `revision_before_present:
true` en las dos; queda en `seed.cross_project_dep_completion` del
recibo). Sin ese paso la copia de laboratorio no representa la
semilla de la referencia y la caja de resumen no puede mostrar el
impedimento «Espera a ND-101».

## Superficie entregada

- Pestaña Expediente completa (resumen de versión guardada +
  gestión de evidencia por criterio, aceptación, archivos y
  referencias, actividad y descarga), con carga diferida al abrir la
  pestaña y la misma fila de pestañas y guardado que HDB-314/317/319.
  Los parches `0072`–`0074` no eliminan ninguna línea de
  Coordination en el diff (sin aserción de render positivo en la
  vista clásica: `fallback_clasico` solo prueba la ausencia de
  Studio) y en modo creación la pestaña muestra su guarda sin
  tarea.
- Cliente: lectura de evidencia con frescura exigida, aceptación,
  referencias/adjuntos clasificados, plano observado del dossier
  (reserva y ejecuciones) y descarga de la exportación en
  `src/web/lib/api.ts`; los handlers viven en `TaskDetails.tsx` y el
  dibujo en `StudioTaskPanel.tsx` (parches `0072`–`0074`, `all_match:
  true`, 74 parches en el manifiesto; el focal
  `capability_traversal` aserta el conteo y los SHA, y su salida está
  persistida en `capability-traversal.txt`).
- Servidor: `GET /api/tasks/{id}/evidence/export` en
  `crates/hodei-boards/src/interfaces/local_api.rs`. Equivalencia
  funcional verificada con `GET .../evidence`: misma carga visible
  (`claim_route_load`; en perfil hosted, `hosted_visible_tasks` y
  404 uniforme «Task {id} not found»), mismo confinamiento hosted
  (`hosted_dir_confined` sobre `.evidence` y
  `file_confined_to_root` sobre el fichero de registro, con
  auditoría `task.evidence.export`/`traversal_denied` y 404
  uniforme «Task not found»). La rama hosted construye el
  documento con `store.load` + `build_export`, lo mismo que
  `task_evidence::export` (CLI); la rama local llama directamente
  a `task_evidence::export`. Sin cambios en el núcleo de evidencia
  ni en CLI/MCP.

## Excepciones propuestas (revisión independiente)

1. **Regiones entregadas.** Solo la hoja con Expediente activa
   (R9-11). El rail es R9-02 y queda fuera. La sección Propuestas
   del prototipo se omite: no existe endpoint de lista (reservado a
   R9-20) y simular un conteo fabricaría un dato; en la semilla vale
   cero y queda bajo el pie fijo en los tres tamaños. Su ausencia
   desplaza el pie en flujo a 390×844, declarado fuera de región y
   excluido del alcance de bordes móvil.
2. **Huella de revisión frente a contador.** El producto no almacena
   un contador de revisiones: la píldora `meta` y la fila «Versión
   guardada» muestran la huella real del fichero (`sha256[:8]`)
   frente al «Revisión 1»/«r1» del prototipo. Coste medido en
   run2 (la persistida): `meta` 1 418 px y `version` 80 px por
   tamaño; los rects
   `meta_pill` y `version` no forman parte de `edge_deltas`.
3. **Vocabulario de estado y completado de semilla.** La semilla usa
   «Pendiente» frente al «Por hacer» del prototipo (slice `caja`,
   587 px). El impedimento sí coincide literalmente («Espera a
   ND-101») porque el Expediente lo deriva de las dependencias
   guardadas contra el corpus del workspace que Relaciones ya carga
   (parches `0073`/`0074`), mientras Detalle conserva su puerta de
   readiness entregada (una dependencia de otro proyecto se lee
   como ausente allí): misma dependencia, dos superficies, declarado
   en vez de ocultado. La arista se completa en la copia por el PUT
   del proyecto propietario (sección anterior), porque la semilla
   compartida la descarta al escribir.
4. **Etiquetas de documentos y decisiones.** El candidato muestra
   los identificadores reales de la copia («<id> · <título>» con la
   numeración asignada por Rust) frente a las claves del prototipo
   (`HOD-DOC-`/`HOD-ADR-`). Los botones quedan bajo el pie fijo
   fuera de la región visible en los tres tamaños, sin coste en la
   región entregada.
5. **«Aceptada» acotada.** En la fila de evidencia significa
   aceptación registrada contra la revisión vigente de la tarea
   (`record.taskRevision` == revisión actual del informe fresco).
   La confirmación canónica del contrato se muestra en la gestión
   como «Registrada, pendiente de confirmación canónica» y nunca se
   inventa. Una aceptación de una revisión anterior se presenta
   como obsoleta y no cuenta (AC3).
6. **Lector de pantalla real: NOT_RUN** (sin SR en el entorno; queda
   la evidencia de foco, teclado y ARIA de los recorridos).
7. **Pintura del anillo de foco: NOT_RUN** como afirmación pixel.

## Riesgos

- La aceptación cuenta solo contra la revisión vigente que observó
  el informe fresco: guardar la tarea con cualquier cambio deja la
  evidencia anterior como «Revisar vigencia» hasta aceptar de nuevo.
  Es el comportamiento AC3 pedido, pero quien espere que «aceptada»
  sobreviva a una edición menor verá el criterio como no aceptado.
- El soporte declarado desde la hoja nunca deriva `verified` (eso
  exige ejecución real por CLI/MCP con `--run`): se presenta como
  «Disponible» si su artefacto resuelve y «Declarada» en caso
  contrario. La frescura del contrato solo degrada a
  `stale-revision` los soportes `verified`; la hoja aplica la misma
  regla de revisión observada a la aceptación para cumplir AC3, sin
  tocar la derivación Rust.
- Los localizadores de artefacto se guardan verbatim por contrato
  (nunca se copian ni se abren al escribir): uno absoluto o que
  escape del proyecto se almacena pero deriva `not-available` sin
  estadísticas ni aperturas (medido en los negativos de API). La
  hoja solo ofrece archivos autorizados clasificados por Rust y
  nunca muestra rutas absolutas del servidor (un localizador
  absoluto heredado se muestra con «…/» + nombre).
- El actor de la evidencia y de la aceptación es el actor local
  almacenado (`hodei-local-actor`, «local» por defecto): la
  aceptación lo declara explícitamente en el contrato (`acceptBy`)
  y nunca lo sustituye por el responsable de la tarea.
- El veredicto numérico se lee junto a `element_slices`: cualquier
  exceso sobre el 1 % queda descompuesto por elemento (grupos +
  resto reconciliado) y las excepciones acotan su causa medida. La
  revisión independiente debe aceptar o rechazar cada excepción.
- NOT_RUN honestos además de las excepciones 6–7: expediente en modo
  creación (solo la guarda renderizada), pantalla Ejecuciones
  R9-22 (los botones navegan a la vista declarada existente),
  propuestas R9-20, perfil hosted de las escrituras de evidencia
  (fallan cerradas) y corrección medida de la revisión independiente
  (esta corrida es la primera evidencia de R9-11).

## Reproducción

```bash
# Arnés (completo, con volcado de expediente sembrado):
python3 compat/runner/hdb320_receipt.py --kit /tmp/muse-r9-85Tbsb
# --out permite elegir otro directorio de evidencia.

# Verificación offline del recibo contra el manifiesto firmado:
python3 compat/runner/hdb320_receipt.py --verify compat/evidence/hdb-320/receipt.json

# Self-test offline (identidad, slices sintéticos, firma):
python3 compat/runner/hdb320_receipt.py --self-test

# Focal persistido (conteo de parches y manifiesto):
CARGO_BUILD_JOBS=2 cargo test -p hodei-boards --test capability_traversal s24_studio_continuity_52_catalog_and_negative_controls -j2
```

El recibo se genera en un `mktemp` efímero: el kit se verifica
contra `SHA256SUMS` y `Visual.csv` en cada corrida, el proyecto de
laboratorio se siembra desde el kit con copias desechables por
corrida (con el completado de arista declarado arriba) y nada en el
repo de la persona se toca fuera de `compat/evidence/hdb-320/`.
