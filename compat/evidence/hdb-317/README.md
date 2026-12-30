# HDB-317 — Pestaña Ejecución de la ficha (R9-08)

**Veredicto de producto: PASS numérico en los tres tamaños**
(0,165 % / 0,207 % / 0,443 % de píxeles con diferencia máxima RGB > 32,
frente al ≤1 % de AC5; bordes a 0,0 px y planos a 0 en los tres casos).
**Integridad del arnés: PASS** (138 referencias verificadas, semilla/CLI
sin discrepancias, dos corridas idénticas, recorridos ejecutados y
negativos detectados). La única fuente de píxeles sobre el umbral es la
píldora de revisión (huella real del fichero frente al «Revisión 1» del
prototipo), ya declarada en HDB-314: 1 457 px en cada tamaño, resto 0
salvo 2 px de ruido en dos casos (1440 archivos, 1280 notas) y 0 en
390. La descomposición por elemento
(`element_slices` en el recibo) reconcilia exacta: suma de grupos +
resto = total de la región, con resto 0 en los tres casos.

## Qué se entrega (parches `0053` a `0055` sobre `src/web`)

| Parche | Cambio |
| --- | --- |
| `0053` | Pestaña Ejecución en `StudioTaskPanel.tsx` (definición de terminado editable con contador, plan, notas y resumen) cableada al mismo estado de formulario de `TaskDetails`, sin segundo sistema de guardado; validación de fila DoD vacía espejo de la de criterios (error nombra el campo, activa Ejecución y devuelve el foco a la fila) |
| `0054` | Resumen final a 3 filas como el prototipo (81 px medidos) |
| `0055` | Campo «Archivos modificados · una ruta por línea» de la pestaña, sobre el mismo estado y el mismo payload de guardado (`modifiedFiles` ya aceptado por la API local); texto sincronizado como el de etiquetas (inicio, reset y restauración de borrador) |

Sin duplicar el motor: la hoja reutiliza el estado, el guardado con
`expectedRevision` (409 `TASK_CHANGED`), el borrador por Escape, el
descarte con confirmación y los diálogos de HDB-314; Rust conserva la
autoridad de datos, revisión y validaciones (una fila DoD con salto de
línea la rechaza el servidor con «must be a single line» tanto en
creación como en edición, como los criterios; la edición solo hacía
trim y escribía la línea huérfana antes de la corrección HDB-338 sobre
`normalize_checklist_text` en `mutate.rs`; evidencia del PUT antes/
después —multilínea 400 con sha256 inalterado `654d82b3…`, normal 200
con relectura CLI sin huérfana— en `hdb338-put-verification.txt`, y
focal de edición en `hdb338-dod-multiline-focal.txt`). La presentación
clásica queda intacta sin la preferencia
Studio (recorrido `fallback_clasico`). Manifiesto: 55 parches,
`all_match: true`; procedencia y huellas en
`crates/hodei-boards/assets/web/NOTICE.md` («Pestaña Ejecución de la
ficha Studio (HDB-317 / R9-08)»); el conteo de
`crates/hodei-boards/tests/capability_traversal.rs` se actualiza a 55 y
su salida focal se persiste en `capability-traversal.txt`.

## Método y región entregada

Arnés `compat/runner/hdb317_receipt.py` (extiende `hdb314_receipt.py`):
semilla R9 reconstruida por CLI en un directorio temporal, servidor del
binario candidato en modo workspace (3 proyectos, HOD primero),
capturas Playwright/Chromium a 1440×900, 1280×720 y 390×844 con reloj
fijo `2026-12-29T12:00:00Z` y locale `en-US`, y recorridos reales con
relectura en disco (fichero de la tarea: sha256 y texto crudo), CLI
(`task view --json`) y MCP (`task_view` por stdio) tras cada escritura.

- Región entregada: la propia hoja con Ejecución activa — escritorio
  `x=[W-980,W)`, `y=[0,H)`; móvil `x=[0,W)`, `y=[0,H)`. El raíl es
  R9-02, la barra superior R9-03 y la superficie bajo el fondo R9-04;
  no se comparan.
- Bandas diagnósticas cortadas en marcas DOM medidas sobre el prototipo
  renderizado localmente en este mismo Chromium y registradas en
  `visual.landmarks_prototype`: cabecera / título / pestañas / DoD /
  plan / notas / resumen / pie. El render local del prototipo coincide
  con el PNG del kit al 0,000 % en los tres tamaños
  (`visual.same_rasterizer_kit_vs_local`): el rasterizador no explica
  ningún residuo.
- Descomposición por elemento: el *slicer* atribuye cada píxel sobre el
  umbral al primer grupo cuyo rect DOM del prototipo lo contiene
  (cabecera, título, meta, pestañas, DoD con su cabecera y filas, plan,
  notas, resumen, archivos, pie), persiste los conteos y los reconcilia
  con el total de la región (`sum_pixels_over` + `remainder_pixels_over`).
- Bordes: rects DOM candidato frente a prototipo local (tolerancia
  ≤4 px CSS, ≤6 px en móvil). Planos: medianas RGB en puntos derivados
  de los rects (tolerancia ±5 por canal).

## Píxeles con diferencia máxima RGB > 32 (AC5: ≤1 % en la región)

| Caso | Región | meta | archivos/notas | Resto de grupos | Veredicto |
| --- | ---: | ---: | ---: | ---: | --- |
| ejecución 1440×900 | 0,165 % (1 459 px) | 1 457 | 2 (archivos) | 0 | REQUIERE_REVISIÓN |
| ejecución 1280×720 | 0,207 % (1 459 px) | 1 457 | 2 (notas) | 0 | REQUIERE_REVISIÓN |
| ejecución 390×844 | 0,443 % (1 457 px) | 1 457 | 0 | 0 | REQUIERE_REVISIÓN |

Bordes: `edge_max_delta = 0,0` px en los tres tamaños (todos los rects
—panel, cabecera, título, meta, pestañas, pestaña Ejecución, cabecera
y filas DoD, plan/notas/resumen/archivos con sus etiquetas, pie,
Guardar y Descartar— coinciden con el prototipo local). Planos:
`flat_max_delta = 0` en los tres tamaños. Inventario medido por caso
(`control_inventory` en el recibo): ningún landmark candidato ausente
frente a prototipo presente y ningún control interactivo ausente en los
tres casos. Fuera de la región solo hay contenido bajo el *fold*
desplazable no capturado en el *viewport* (a 1440 `archivos`; a 1280
`notas`, `resumen` y `archivos`; a 390 `resumen`, `archivos`, `foot`,
`save` y `discard`): elementos desplazables, no recortes. La primera
corrida de calibración (sin el campo Archivos) midió el desplazamiento
exacto que ese campo ausente causaba en el pie móvil en *flow*
(99,84 px = 85,84 px de campo + 14 px de gap, con 0 píxeles visibles);
el parche `0055` lo entrega y el desplazamiento desaparece (0,0 px).

## Recorridos (reales, con relectura en disco, CLI y MCP)

| Recorrido | Resultado | Evidencia medida |
| --- | --- | --- |
| Editar Ejecución y guardar (HOD-101) | PASS | Plan ampliado, DoD editado/marcado/añadido, notas, resumen y archivos modificados escritos; alternadas Detalle→Relaciones→Ejecución sin perder el borrador; al guardar, el diff CLI campo a campo es exactamente `definitionOfDone`, `finalSummary`, `implementationNotes`, `implementationPlan`, `modifiedFiles` (el resto, byte a byte intacto en el fichero: título y descripción originales presentes en el texto crudo); sha256 del fichero `29860988…` → `6eda6d31…`; MCP `task_view` contiene plan, notas, resumen y los textos DoD nuevos |
| Negativo AC3: DoD vacío (HOD-102) | PASS | Fila DoD vacía añadida y plan tecleado; al guardar, error «Completa o elimina el elemento de definición de terminado vacío.», foco en `studio-dod-input-2`, texto del plan intacto, Detalle conserva su descripción y al volver el borrador sigue ahí; sha256 en disco idéntico antes/después del intento (`e7118e8c…`) y CLI sin cambios; al completar la fila, el mismo borrador guarda y la CLI muestra plan y DoD nuevos |
| Conflicto 409 heredado (HOD-103) | PASS | Con el plan editado en Ejecución abierto, la CLI cambia el título; al guardar aparece «La versión guardada cambió. Se conserva tu edición.», el borrador de plan se conserva, la CLI mantiene título y plan originales; Escape lo restaura al reabrir la pestaña y Descartar (con confirmación) recupera el plan de la CLI y el foco vuelve a la tarjeta |
| Pestañas reservadas restantes | PASS | Ejecución ya no es slot (plan visible); Conversación (R9-10), Expediente (R9-11) y el resto de Relaciones (R9-09) nombran su tarea; el campo de subtarea sigue visible en Relaciones |
| Fallback clásico (Studio desactivado) | PASS | Sin raíz Studio ni hoja; la presentación clásica queda intacta |
| Lector de pantalla real | **NOT_RUN** | Sin lector de pantalla en el entorno; queda la evidencia de foco/teclado/ARIA de los recorridos |

Negativo API directo (PUT `/projects/hod/api/tasks/HOD-101` con
`expectedRevision` obsoleta, sin mutar): HTTP 409
`Task HOD-101 has changed…` con código `TASK_CHANGED`; tras el intento,
HOD-101 conserva su título por CLI. El focal
`capability_traversal::s24_studio_continuity_52_catalog_and_negative_controls`
pasa con el manifiesto a 55 parches (salida en
`capability-traversal.txt`).

Nota de comportamiento heredado medida por el recorrido: el payload de
DoD se diferencia por texto (editar un elemento equivale a quitar el
texto viejo y añadir el nuevo al final); el recorrido aserta el conjunto
resultante y el estado marcado por texto, no la posición.

Integridad: 138 referencias verificadas contra `SHA256SUMS` (0 ausentes,
0 alteradas); CLI frente a semilla 0 discrepancias en ambas corridas;
determinismo Δ 0,000 en los tres casos; negativos fuera de línea (recibo
falsificado, referencia sustituida, región desplazada, slices)
detectados (`--self-test` PASS); aislamiento (backlog del usuario y
árbol del repo sin cambios fuera de la evidencia temporal) PASS.

## Excepciones (pendientes de revisión independiente, AC5)

1. **Región entregada = la hoja con Ejecución activa** (R9-08). El raíl
   es R9-02, la barra superior R9-03 y la superficie bajo el fondo R9-04.
2. **Pestañas reservadas restantes y propuesta reservada**:
   Conversación (R9-10) y Expediente (R9-11) son slots nombrados;
   Relaciones (R9-09) reserva dependencias, documentos y adjuntos y
   conserva la creación de subtareas. «Proponer cambio» declara R9-20:
   no existe endpoint de lista de propuestas. Mapeo a AC5 («sin
   controles ausentes»): estos controles visibles abren su declaración
   en vez de simular la superficie, acotado a esta tarea. Ejecución ya
   no está en este apartado: está entregada.
3. **Píldora de revisión**: huella real del fichero (`sha256[:8]`)
   frente al contador «Revisión 1» del prototipo; el producto no
   almacena contador de revisiones. Coste medido: el slice `meta`
   completo (1 457 px en cada tamaño; es la totalidad del residuo
   sobre el umbral en los tres casos).
4. **Nombres de estado configurados**: «Pendiente/En curso/Terminada»
   (autoridad Rust) frente a «Por hacer»/… del prototipo en la tarjeta
   bajo el fondo; sin coste dentro de la región (0 px fuera de `meta`).
5. **Lector de pantalla real: NOT_RUN** (sin SR en el entorno).
6. **Alcance no reejercitado de HDB-314**: 317 no reejercita el
   guardado completo desde Detalle, la creación de subtarea en
   Relaciones ni el clic en «Proponer cambio» (R9-20) de HDB-314; se
   heredan con el código intacto salvo sincronización de
   `modifiedFiles`.

## Riesgos

- El veredicto numérico es PASS en los tres tamaños con margen (peor
  caso 0,443 % frente al 1 %); el único residuo es la píldora de
  revisión heredada de HDB-314. La revisión independiente solo debe
  pronunciarse sobre las excepciones 2 y 3.
- El borrador por Escape vive en la pestaña (mapa en memoria, como el
  buffer del prototipo): recargar la página lo pierde.
- El texto de archivos modificados se sincroniza con los mismos puntos
  que el de etiquetas (inicio, reset, restauración y refresco sin
  suciedad); una edición inline clásica simultánea no ocurre en la
  misma vista (la hoja sustituye a la presentación clásica).

## Reproducción

```sh
# Kit R9 (mismo ZIP que en HDB-309/HDB-314) y binario release del worktree
unzip -o Hodei-Boards-Studio-R9.zip -d /tmp/muse-r9-hdb317
CARGO_BUILD_JOBS=2 cargo build --release --target x86_64-unknown-linux-gnu -j2 -p hodei-boards

python3 compat/runner/hdb317_receipt.py --self-test
python3 compat/runner/hdb317_receipt.py --binary /var/mnt/DiscoChino2-fast/cargo-targets/x86_64-unknown-linux-gnu/release/hodei-boards --kit /tmp/muse-r9-hdb317
python3 compat/runner/hdb317_receipt.py --verify compat/evidence/hdb-317/receipt.json
```

El bundle web se reconstruye con
`scripts/rebuild_web_bundle.py --oracle <checkout-oraculo> --write-assets
--out-manifest crates/hodei-boards/assets/web/manifest.json` (en un
worktree bajo `lab/worktrees/` conviene pasar `--oracle` explícito).
