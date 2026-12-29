# HDB-311 — Superficie de colección y tarjeta compartida (R9-04)

**Veredicto de producto: FAIL por un caso (tablero a 1280×720, 1,070 % frente al ≤1 % de AC5).**
**Integridad del arnés: PASS** (referencias verificadas, semilla/CLI sin
discrepancias, dos corridas idénticas, recorridos ejecutados y negativos
detectados). El exceso del caso 1280 está trazado hasta datos que el
candidato aún no tiene (propuestas y reservas de coordinación; ver
«Excepciones») y se somete a revisión independiente, como pide AC5. Los
otros cinco casos cumplen AC5 y las tres primeras bandas (cabecera,
pestañas y resumen) miden 0,000 % en los seis casos.

## Qué se entrega (parches `0021` a `0030` sobre `src/web`)

| Parche | Cambio |
| --- | --- |
| `0021` | Superficie Studio de colección: cabecera de proyecto (título, contador, «Nueva tarea»), pestañas Tablero/Lista con Flujo/Multiproyecto/Listas para empezar/Filtros/Vistas declarados o funcionales, fila de resumen compartida, columnas por estado configurado, tarjeta compartida tablero/lista (`TaskCard` en variante Studio: checkbox, prioridad, píldora con aviso, progreso de criterios, responsable y avatar), `studio-board.css`, `StudioSummaryRow.tsx` |
| `0022` | Importa `useCallback` en `Board` y alinea la cabecera móvil (padding superior 65,85 px) |
| `0023` | Igualación fina: fila de tarjeta (clase CSS correcta), prioridad capitalizada y comparada sin distinción de caso, iconos Lucide con los trazados exactos del prototipo |
| `0024` | Metadatos de lista a 14 px (la celda final del prototipo es `.row` sin `.tend`), altura de fila de tarjeta y iconos de la fila de resumen |
| `0025` | El botón «Move» accesible descansa fuera de flujo sobre el borde de la tarjeta y se revela al enfocar, al pasar el ratón o con su panel abierto |
| `0026` | Interlineado de la fila de tarjeta fijado a 17,75 px (el 1,48 genérico computa 17,76 px y deriva las líneas base) |
| `0027` | Test: permite solo la Inter embebida `data:` en la aserción «sin url(» de la capa a11y (fallo preexistente desde HDB-309) |
| `0028` | Importa `TASK_LAYOUT_PATHS` en las pestañas Studio (sin él, el clic lanzaba `ReferenceError` y no navegaba en workspace) |
| `0029` | Restaura el scroll al volver solo tras cargar las tareas |
| `0030` | Sigue el scroll Studio en continuo (`onScroll`): al cambiar de vista, la disposición más corta ya había recortado `scrollTop` al guardar tarde |

Sin duplicar el motor: la tarjeta es un componente compartido
(`TaskCard` con variantes `board`/`list` de la misma presentación), los
movimientos usan `moveTasks`/`reorderTask` existentes y Rust conserva la
autoridad de estados, orden y datos. La presentación clásica queda intacta
con la navegación Studio desactivada. La superficie reutiliza la Inter
embebida por el parche `0019` (sin declarar otra fuente) y no añade
paquetes al grafo JS (137 paquetes, igual que en HDB-309). Manifiesto:
30 parches, `all_match: true`; procedencia y huellas en
`crates/hodei-boards/assets/web/NOTICE.md` («Superficie de colección
Studio (HDB-311 / R9-04)»).

## Método y región entregada

Arnés `compat/runner/hdb311_receipt.py` (extiende `hdb309_receipt.py` y
`hdb308_receipt.py`): semilla R9 reconstruida por CLI en un directorio
temporal, servidor del binario candidato en modo workspace (3 proyectos,
HOD primero), capturas Playwright/Chromium a 1440×900, 1280×720 y
390×844 con reloj fijo `2026-12-29T12:00:00Z`, y recorridos reales de
teclado (Tab/Enter/flechas) y ratón (arrastre) con relectura CLI
(`task view <id> --json`) tras cada movimiento.

- Región entregada: escritorio `x=[234,W)`, `y=[60,H)`; móvil
  `x=[0,W)`, `y=[100,H)`. El raíl es R9-02 y la barra superior R9-03
  (tareas anteriores); no se comparan.
- Bandas diagnósticas cortadas en marcas DOM medidas sobre el prototipo
  renderizado localmente en este mismo Chromium y registradas en
  `visual.landmarks_prototype`: cabecera / pestañas / resumen /
  contenido. El render local del prototipo es pixel-idéntico a los PNG
  del kit en la región (0,000 % en los seis casos,
  `visual.same_rasterizer_kit_vs_local`): el rasterizador no explica
  ningún residuo.
- Bordes: rects DOM candidato frente a prototipo local (tolerancia
  ≤4 px CSS, ≤6 px en móvil). Planos: medianas RGB en puntos derivados
  de los rects (tolerancia ±5 por canal).

## Píxeles con diferencia máxima RGB > 32 (AC5: ≤1 % en la región)

Porcentaje calculado por código en cada caso (`visual.run1[].bands`, en
`receipt.json`); la corrida 2 es idéntica (Δ 0,000 en los seis casos).

| Caso | Región | cabecera | pestañas | resumen | contenido | Veredicto |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| tablero 1440×900 | 0,820 % | 0,000 % | 0,000 % | 0,000 % | 1,046 % | REQUIERE_REVISIÓN |
| lista 1440×900 | 0,508 % | 0,000 % | 0,000 % | 0,000 % | 0,648 % | REQUIERE_REVISIÓN |
| tablero 1280×720 | **1,070 %** | 0,000 % | 0,000 % | 0,000 % | 1,475 % | **DIFERENCIA** |
| lista 1280×720 | 0,654 % | 0,000 % | 0,000 % | 0,000 % | 0,902 % | REQUIERE_REVISIÓN |
| tablero 390×844 | 0,482 % | 0,000 % | 0,000 % | 0,000 % | 0,724 % | REQUIERE_REVISIÓN |
| lista 390×844 | 0,561 % | 0,000 % | 0,000 % | 0,000 % | 0,843 % | REQUIERE_REVISIÓN |

Bordes: `edge_max_delta = 0,0` px en los seis casos (todas las marcas —
título, pestaña Tablero, botón «Seleccionar visibles», cabecera de
columna, primera tarjeta/fila— coinciden a la centésima). Planos:
`flat_max_delta = 0` en los seis casos. Sin controles ausentes o
recortados en la región (recorrido móvil: columnas apiladas a x=14,
ancho 362 px, «Nueva tarea» dentro del viewport y sin scroll horizontal).

El residuo del tablero vive solo en la banda de contenido y se descompone
medido (1280×720, 7 390 px): cabeceras de columna 867 px (nombres de
estado configurados «Pendiente»/«Terminada» frente a los fijos del
prototipo), tarjetas HOD-101/HOD-102 1 023 px (píldoras «Espera a
ND-101»/«Espera a PK-101» ausentes: dependencias entre proyectos no
importadas a la tienda, alcance de la semilla HDB-308), tarjeta HOD-104
967 px y cascada de desplazamiento de HOD-105/HOD-106 4 533 px. La
causa de la cascada: sin endpoint de lista de propuestas (llega con
R9-20) ni reservas en el payload de lista, HOD-104 no muestra la píldora
«Revisión» (botón, 24,68 px) ni el candado de reserva; su tarjeta mide
1,66 px menos que la del prototipo y todo lo que sigue en la columna
«En curso» se dibuja 1,66 px arriba. A 1440×900 el mismo residuo
absoluto diluye al 0,820 % y cumple.

## Recorridos (reales, con relectura CLI)

| Recorrido | Resultado | Evidencia medida |
| --- | --- | --- |
| Cambiar tablero↔lista conserva selección y posición | PASS | Checkbox «Seleccionar HOD-101» marcado en tablero, en lista y de vuelta; scroll del contenedor 85 antes y 85 al volver |
| Mover con teclado en tablero (HOD-102 Pendiente→En curso) | PASS | Tab real hasta «Move HOD-102» (15 Tab), panel por teclado (Tab, ↓, Tab, Enter); CLI: `status = En curso`; la tarjeta aparece en la columna En curso |
| Mover con ratón en tablero (HOD-103 Pendiente→En curso) | PASS | Arrastre real con `mouse-drag` (20 pasos) hasta la columna En curso; CLI: `status = En curso` |
| Mover con teclado en lista (HOD-107 Terminada→Pendiente) | PASS | 26 Tab hasta «Move HOD-107», ↑↑ y Enter; CLI: `status = Pendiente`; la fila muestra «Pendiente» |
| Rechazo de movimiento revierte y explica | PASS | Con el panel abierto, archivado por CLI (`Archived task HOD-105`, rc 0) y confirmado el movimiento a Terminada: aviso «Could not move HOD-105. Task HOD-105 not found.», CLI `archived = true` con estado intacto y HOD-105 fuera de la columna Terminada (la tarjeta no adopta el destino) |
| Pestañas declaradas Flujo/Multiproyecto/Vistas | PASS | Cada aviso nombra su tarea: R9-09, R9-06 y R9-05 |
| Móvil 390×844: columnas apiladas sin recortes | PASS | 3 columnas a x=14, ancho 362 px, y=348,91 / 902,09 / 1623,34; `scrollWidth = 390` |
| Fallback clásico (Studio desactivado) | PASS | h1 «Tasks», sin raíz Studio, botón «New task» presente |
| Lector de pantalla real | **NOT_RUN** | Sin lector de pantalla en el entorno; el árbol de accesibilidad de Playwright ni siquiera está disponible en esta versión (`Page` sin atributo `accessibility`). Queda la evidencia de foco/teclado/ARIA de los recorridos |

Negativos API directos (POST `/projects/hod/api/tasks/move`, sin mutar):

- ID inexistente: HTTP 200 con `failures: [{"taskId": "HOD-999",
  "reason": "Task HOD-999 not found."}]`.
- Estado inválido: HTTP 400 `Invalid status: EstadoInexistente. Valid
  statuses are: Pendiente, En curso, Terminada`.
- Tras ambos, HOD-101 sigue `Pendiente` por CLI.

Integridad: 138 referencias verificadas contra `SHA256SUMS` (0 ausentes,
0 alteradas); CLI frente a semilla 0 discrepancias en ambas corridas;
orden de lista = semilla (… HOD-109, HOD-104.1 última) sin divergencia;
negativos fuera de línea (recibo falsificado, referencia sustituida,
orden permutado, región desplazada) detectados (`--self-test` PASS);
aislamiento (backlog del usuario y árbol del repo sin cambios fuera de
la evidencia temporal) PASS.

## Excepciones (revisión independiente, AC5)

1. **Barra superior fuera de la región** (escritorio y móvil): es R9-03;
   el raíl es R9-02. La región entregada empieza bajo la banda superior.
2. **Flujo, Multiproyecto y Vistas declarados**: abren un aviso que nombra
   su tarea (R9-09, R9-06, R9-05) en vez de simular la superficie.
3. **Nombres de estado configurados**: «Pendiente»/«En curso»/«Terminada»
   (autoridad Rust) frente a los fijos del prototipo
   «Por hacer»/«En curso»/«Hecho»; AC3 prohíbe perder estados
   configurados. Su coste está medido en cabeceras y celdas de estado.
4. **Dependencias entre proyectos no importadas** (ND-101, PK-101;
   alcance de semilla de HDB-308): faltan las píldoras «Espera a …» de
   HOD-101 y HOD-102. Las dependencias dentro de la tienda sí avisan
   («Falta respuesta» en HOD-103, «Espera a HOD-101» en HOD-104.1).
5. **Propuestas y reservas**: sin endpoint de lista de propuestas (R9-20)
   y sin reservas en el payload, HOD-104 no muestra «Revisión» ni el
   candado; su tarjeta es 1,66 px más baja y desplaza el resto de la
   columna «En curso». Es la causa del 1,070 % a 1280×720.
6. **ID de subtarea**: la clave de semilla HOD-116 se asigna como
   HOD-104.1 (esquema Rust con puntos, vía el mapa de semilla); los
   glifos del ID difieren de la numeración plana del prototipo.
7. **«Move» accesible fuera de flujo**: descansa invisible sobre el borde
   de la tarjeta y se revela al enfocar (teclado), al pasar el ratón o
   con el panel abierto; permanece en el orden de tabulación con su
   etiqueta ARIA en ambas vistas (los recorridos lo ejercen solo con
   teclado). La superficie del prototipo no tiene botón «Move»
   persistente; AC2/AC3 exigen su operabilidad, no su visibilidad.
8. **Controles solo clásicos**: la búsqueda de texto, la densidad y el
   modo de carriles por hito no forman parte de la superficie Studio; los
   filtros y «Listas para empezar» siguen en la fila de pestañas/panel,
   la densidad se hereda de la preferencia clásica y la búsqueda de
   texto vive en la barra superior (R9-03) y en los filtros por URL.
9. **Lector de pantalla real: NOT_RUN** (sin SR en el entorno).

## Riesgos

- El veredicto de producto es FAIL solo por el caso 1280×720 (1,070 %):
  si la revisión independiente acepta la excepción 5 (datos de
  propuestas/reservas de tareas posteriores), el resto cumple AC5 con
  margen (peor caso restante: 0,820 %). Si no, el trabajo restante es
  de datos (endpoint de propuestas/reservas en lista), no de presentación.
- El botón «Move» revelado al enfocar/hover es una decisión de paridad
  con el prototipo: un revisor puede preferir un control siempre visible
  asumiendo su coste en píxeles (medido: ~0,3 pp en escritorio).
- La restauración de scroll se sigue en continuo; en móvil el contenedor
  interior no desplaza (desplaza el marco `Layout`, fuera de esta
  superficie): la posición al volver en móvil no está medida.
- La densidad compacta hereda los ajustes CSS del prototipo sin caso
  visual propio en esta tarea (las matrices fijan zonas y tamaños, no
  densidades).

## Reproducción

```sh
# Kit R9 (mismo ZIP que en HDB-309) y binario release del worktree
unzip -o Hodei-Boards-Studio-R9.zip -d /tmp/muse-r9-hdb311
CARGO_BUILD_JOBS=2 cargo build --release --target x86_64-unknown-linux-gnu -j2 -p hodei-boards

python3 compat/runner/hdb311_receipt.py --self-test
python3 compat/runner/hdb311_receipt.py --binary /tmp/hdb311-bin/hodei-boards --kit /tmp/muse-r9-hdb311
python3 compat/runner/hdb311_receipt.py --verify compat/evidence/hdb-311/receipt.json
```

El bundle web se reconstruye con
`scripts/rebuild_web_bundle.py --oracle <checkout-oraculo> --write-assets
--out-manifest crates/hodei-boards/assets/web/manifest.json` (en un
worktree bajo `lab/worktrees/` conviene pasar `--oracle` explícito).
