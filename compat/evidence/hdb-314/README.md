# HDB-314 — Marco de ficha y pestaña Detalle (R9-07)

**Veredicto de producto: FAIL numérico en los tres casos «detalle»
(2,582 % / 1,517 % / 1,149 % frente al ≤1 % de AC5), pendiente de la
revisión independiente como excepción justificada acotada a la nota de
bloqueo ausente como dato.**
**Integridad del arnés: PASS** (referencias verificadas, semilla/CLI sin
discrepancias, dos corridas idénticas, recorridos ejecutados y negativos
detectados). Los tres casos «nueva» cumplen AC5 (0,065 % / 0,100 % /
0,173 %, bordes y planos a 0). El exceso de «detalle» está descompuesto
por elemento en el recibo (`element_slices`): la dependencia cruzada
ND-101 no está importada en la tienda de la semilla (misma causa que la
excepción 4 de HDB-311), por lo que la nota «Espera a ND-101» no se
dibuja y todo lo que sigue sube 59 px.

## Qué se entrega (parches `0031` a `0037` sobre `src/web`)

| Parche | Cambio |
| --- | --- |
| `0031` | `StudioTaskPanel.tsx` y `studio-task.css`: hoja ancha (`min(980px,100%)`), cabecera fija, título editable, píldora de revisión, cinco pestañas, rejilla de campos, criterios y pie fijo con las métricas del prototipo |
| `0032` | Rama `studio` en `TaskDetails` y cableado en `App`: Detalle como borrador hasta Guardar sobre el mismo motor (revisión comprobada al guardar), Escape que conserva la edición en la pestaña, descarte explícito, conflicto sin sobrescribir, Relaciones con creación de subtareas y slots reservados nombrados |
| `0033` | Título a 19px/630 con la especificidad del prototipo, «Sin guardar» solo tras editar, responsable inicial el actor del marco y «Pasar a borrador» operativo en la hoja |
| `0034` | Pie fijo insetado al ancho del cuerpo (20 px desktop, 14 px móvil) |
| `0035` | Marcador del título en gris normal y responsable inicial del actor |
| `0036` | Interbloques a 14 px, alto del input de fecha a 40,3 px y marcador del título al gris/peso del kit |
| `0037` | Escape tras el conflicto aunque el foco haya caído a `body` al bloquearse Guardar; pie desktop a 14 px del cuerpo |

Sin duplicar el motor: la hoja reutiliza el estado, el guardado con
`expectedRevision` (409 `TASK_CHANGED`), el archivo/borrador y los
diálogos de confirmación de `TaskDetails`; Rust conserva la autoridad
de datos, estados configurados y revisiones. La presentación clásica
queda intacta sin la preferencia Studio. La hoja reutiliza la Inter
embebida por el parche `0019` (sin declarar otra fuente) y no añade
paquetes al grafo JS. Manifiesto: 37 parches, `all_match: true`;
procedencia y huellas en
`crates/hodei-boards/assets/web/NOTICE.md` («Marco de ficha Studio
(HDB-314 / R9-07)»); el conteo de
`crates/hodei-boards/tests/capability_traversal.rs` se actualiza a 37.

## Método y región entregada

Arnés `compat/runner/hdb314_receipt.py` (extiende `hdb311_receipt.py`):
semilla R9 reconstruida por CLI en un directorio temporal, servidor del
binario candidato en modo workspace (3 proyectos, HOD primero),
capturas Playwright/Chromium a 1440×900, 1280×720 y 390×844 con reloj
fijo `2026-12-29T12:00:00Z` y locale `en-US`, y recorridos reales con
relectura CLI (`task view --json`) y MCP (`task_view` por stdio) tras
cada escritura.

- Región entregada: la propia hoja — escritorio `x=[W-980,W)`,
  `y=[0,H)`; móvil `x=[0,W)`, `y=[0,H)`. El raíl es R9-02, la barra
  superior R9-03 y la superficie bajo el fondo R9-04 (tareas anteriores);
  no se comparan.
- Bandas diagnósticas cortadas en marcas DOM medidas sobre el prototipo
  renderizado localmente en este mismo Chromium y registradas en
  `visual.landmarks_prototype`: cabecera / título / pestañas / campos /
  criterios / pie. El render local del prototipo difiere del PNG del kit
  solo en la zona de fecha (243–437 px según caso,
  `visual.same_rasterizer_kit_vs_local`): el rasterizador no explica
  ningún residuo de presentación.
- Descomposición por elemento: el *slicer* atribuye cada píxel sobre el
  umbral al primer grupo cuyo rect DOM del prototipo lo contiene
  (cabecera, título, meta, pestañas, rejilla con etiquetas, nota,
  descripción con su etiqueta, criterios, pie), persiste los conteos y
  el desplazamiento de la descripción en `element_slices` y los
  reconcilia con el total de la región (`sum_pixels_over` +
  `remainder_pixels_over`).
- Bordes: rects DOM candidato frente a prototipo local (tolerancia
  ≤4 px CSS, ≤6 px en móvil). Planos: medianas RGB en puntos derivados
  de los rects (tolerancia ±5 por canal).

## Píxeles con diferencia máxima RGB > 32 (AC5: ≤1 % en la región)

Porcentaje por código en cada caso (`visual.run1[].bands` y
`element_slices` en `receipt.json`); la corrida 2 es idéntica
(Δ 0,000 en los seis casos).

| Caso | Región | cabecera | título | pestañas | campos | criterios | pie | Veredicto |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| detalle 1440×900 | 2,582 % | 0,000 % | 0,000 % | 0,000 % | 0,650 % | 2,236 % | 7,610 % | DIFERENCIA |
| nueva 1440×900 | 0,065 % | 0,000 % | 0,000 % | 0,000 % | 0,109 % | 0,000 % | 0,003 % | REQUIERE_REVISIÓN |
| detalle 1280×720 | 1,517 % | 0,000 % | 0,000 % | 0,000 % | 0,655 % | 3,592 % | 0,000 % | DIFERENCIA |
| nueva 1280×720 | 0,100 % | 0,000 % | 0,000 % | 0,000 % | 0,133 % | 0,000 % | 0,193 % | REQUIERE_REVISIÓN |
| detalle 390×844 | 1,149 % | 0,000 % | 0,000 % | 0,000 % | 0,959 % | 0,000 % | 0,000 % | DIFERENCIA |
| nueva 390×844 | 0,173 % | 0,000 % | 0,000 % | 0,000 % | 0,174 % | 0,000 % | 0,000 % | REQUIERE_REVISIÓN |

Bordes: `edge_max_delta = 59,0` px en detalle (solo la descripción y, en
móvil, el pie arrastrado por la misma cascada) y `0,0` px en nueva.
Planos: `flat_max_delta = 32` en detalle (punto `note_peach`: melocotón
del prototipo frente a blanco sin nota) y `0` en nueva. Sin controles
recortados en ningún caso; los únicos ausentes son los cubiertos por
las excepciones 2 y 3.

Descomposición de «detalle» (suma de grupos + resto = total de la
región, persistida en `element_slices`):

| Grupo | 1440×900 | 1280×720 | 390×844 |
| --- | ---: | ---: | ---: |
| Meta (píldora de revisión con huella real) | 1 425 | 1 425 | 1 425 |
| Rejilla (estado configurado + fecha por locale) | 512 | 512 | 512 |
| Nota de bloqueo ausente (texto) | 2 062 | 2 062 | 1 380 |
| Descripción y su etiqueta (cascada −59 px) | 5 106 | 4 099 | 0 |
| Criterios (cascada) | 4 329 | 0 | 0 |
| Pie (cascada) | 5 676 | 0 | 0 |
| Resto en huecos entre rects (misma cascada) | 3 660 | 2 605 | 465 |
| **Total** | **22 770** | **10 703** | **3 782** |

En «nueva» todo el residuo es la rejilla (571 px: palabra de estado
configurado y segmento de fecha por locale de la casa) más 0–137 px de
pie. La nota de bloqueo sí se dibuja cuando la dependencia está en la
tienda (recorrido «nota_bloqueo_en_tienda»: HOD-104 muestra
«Blocked by HOD-101»); en HOD-101 la dependencia cruzada ND-101 no está
en la tienda (`dependencies=[]` por API y por CLI), así que no hay dato
honesto que pintar.

## Recorridos (reales, con relectura CLI y MCP)

| Recorrido | Resultado | Evidencia medida |
| --- | --- | --- |
| Crear tarea desde la hoja (HOD-116) | PASS | Título, responsable «Mikel», fecha 2027-03-15, prioridad Baja, etiquetas «Contratos, Calidad» y criterio marcado; CLI y MCP coinciden campo a campo |
| Crear subtarea desde Relaciones (HOD-103.1) | PASS | «Subtarea creada desde Relaciones» guardada con `parentTaskId = HOD-103`; la CLI la lista bajo el padre |
| Nota de bloqueo con dependencia en tienda | PASS | HOD-104 muestra la nota «Blocked by HOD-101» en Detalle |
| Editar responsable/fechas/prioridad/etiquetas/criterios (HOD-102) | PASS | Cambios guardados y releídos por CLI y MCP (responsable, 2027-05-20, Baja, etiquetas, criterio marcado) |
| Volver por Escape conserva scroll y foco | PASS | Scroll del tablero 150 → 150; foco devuelto al título de la tarjeta que abrió la ficha |
| Edición paralela sin sobrescribir (HOD-106) | PASS | Con el borrador abierto, la CLI cambia el título; al Guardar aparece «La versión guardada cambió. Se conserva tu edición.», el borrador se conserva, la CLI mantiene su título, Escape lo restaura al reabrir y Descartar (con confirmación) lo pierde recuperando el foco |
| Negativo: título vacío al crear | PASS | Error «Escribe un título antes de guardar.», la hoja permanece abierta y el conteo API no cambia (12 → 12) |
| Pestañas reservadas y «Proponer cambio» | PASS | Ejecución (R9-08), Relaciones (R9-09), Conversación (R9-10), Expediente (R9-11) nombran su tarea; «Proponer cambio» declara R9-20 sin inventar datos |
| Fallback clásico (Studio desactivado) | PASS | Sin raíz Studio ni hoja; la presentación clásica queda intacta |
| Lector de pantalla real | **NOT_RUN** | Sin lector de pantalla en el entorno; queda la evidencia de foco/teclado/ARIA de los recorridos |

Negativo API directo (PUT `/projects/hod/api/tasks/HOD-101` con
`expectedRevision` obsoleta, sin mutar): HTTP 409
`Task HOD-101 has changed…` con código `TASK_CHANGED`; tras el intento,
HOD-101 conserva su título por CLI.

Integridad: 138 referencias verificadas contra `SHA256SUMS` (0 ausentes,
0 alteradas); CLI frente a semilla 0 discrepancias en ambas corridas;
determinismo Δ 0,000 en los seis casos; negativos fuera de línea (recibo
falsificado, referencia sustituida, región desplazada, slices) detectados
(`--self-test` PASS); aislamiento (backlog del usuario y árbol del repo
sin cambios fuera de la evidencia temporal) PASS.

## Excepciones (pendientes de revisión independiente, AC5)

1. **Región entregada = la hoja** (R9-07). El raíl es R9-02, la barra
   superior R9-03 y la superficie bajo el fondo R9-04.
2. **Pestañas reservadas y propuesta reservada**: Ejecución (R9-08),
   Conversación (R9-10) y Expediente (R9-11) son slots nombrados;
   Relaciones (R9-09) reserva dependencias, documentos y adjuntos y
   entrega solo la creación de subtareas al guardar, exigida por AC2.
   «Proponer cambio» declara R9-20: no existe endpoint de lista de
   propuestas y la semilla no importa propuestas. Mapeo a AC5 («sin
   controles ausentes»): estos controles visibles abren su declaración
   en vez de simular la superficie, acotado a esta tarea.
3. **Nota de bloqueo ausente en HOD-101 (dato ausente)**: la dependencia
   cruzada ND-101 no está importada en la tienda de la semilla (alcance
   de HDB-308); `dependencies=[]` por API y CLI. Es la causa del exceso
   de «detalle» en los tres tamaños (descompuesto arriba) y del punto
   plano `note_peach` (Δ32). Con la dependencia en tienda la nota se
   dibuja (recorrido HOD-104).
4. **Nombres de estado configurados**: «Pendiente/En curso/Terminada»
   (autoridad Rust) frente a «Por hacer»/«En curso»/«Hecho»
   del prototipo; AC3 prohíbe perder estados configurados.
5. **Píldora de revisión**: huella real del fichero (`sha256[:8]`)
   frente al contador «Revisión 1» del prototipo; el producto no
   almacena contador de revisiones.
6. **Fecha por locale de la casa**: el input nativo muestra
   `dd/mm/aaaa` (y `08/01/2027`) frente a `mm/dd/yyyy` (`01/08/2027`)
   del kit; el valor subyacente 2027-01-08 coincide y el render local
   del prototipo en este Chromium da los mismos glifos que el candidato.
7. **Subtarea al crear**: el campo vive en Relaciones de una tarea ya
   guardada; crear tarea + subtarea en el mismo guardado no se acepta
   (AC2 se cumple con los dos recorridos separados).
8. **Pie en borradores/archivadas**: en un borrador abierto se omite
   «Publicar tarea» (la promoción vive en Borradores clásica) y en una
   archivada de solo lectura el pie se reduce a «Cerrar».
9. **Lector de pantalla real: NOT_RUN** (sin SR en el entorno).

## Riesgos

- El veredicto numérico es FAIL solo por los tres casos «detalle»
  (1,149 %–2,582 %): la causa no es de presentación sino el dato ausente
  de la dependencia cruzada en la semilla; «nueva» cumple AC5 con margen
  en los tres tamaños (bordes y planos a 0). El trabajo restante para
  cerrar el número es importar dependencias entre proyectos en la
  semilla (alcance de HDB-308/R9-09), no la hoja.
- El borrador por Escape vive en la pestaña (mapa en memoria, como el
  buffer del prototipo): recargar la página lo pierde.
- La restauración de scroll se midió en escritorio; en móvil el
  contenedor interior no desplaza (desplaza el marco `Layout`).

## Reproducción

```sh
# Kit R9 (mismo ZIP que en HDB-309/HDB-311) y binario release del worktree
unzip -o Hodei-Boards-Studio-R9.zip -d /tmp/muse-r9-hdb314
CARGO_BUILD_JOBS=2 cargo build --release --target x86_64-unknown-linux-gnu -j2 -p hodei-boards

python3 compat/runner/hdb314_receipt.py --self-test
python3 compat/runner/hdb314_receipt.py --binary /var/mnt/DiscoChino2-fast/cargo-targets/x86_64-unknown-linux-gnu/release/hodei-boards --kit /tmp/muse-r9-hdb314
python3 compat/runner/hdb314_receipt.py --verify compat/evidence/hdb-314/receipt.json
```

El bundle web se reconstruye con
`scripts/rebuild_web_bundle.py --oracle <checkout-oraculo> --write-assets
--out-manifest crates/hodei-boards/assets/web/manifest.json` (en un
worktree bajo `lab/worktrees/` conviene pasar `--oracle` explícito).
