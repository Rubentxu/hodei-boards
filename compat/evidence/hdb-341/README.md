# HDB-341 — Remedida en estado correcto y triaje de las 67 DIFERENCIA (R9-28)

HDB-335 comparó las 138 referencias R9-28 sobre un artefacto único y
computó FAIL: 71 REQUIERE_REVISION / 67 DIFERENCIA. Esta tarea
**re-mide en fresco, en el estado correcto**, las 138 sobre el
artefacto actual y clasifica cada una de las 67 caídas de 335 en:

- **A** — captura/veredicto de 335 en estado erróneo: la captura
  fresca en estado correcto cumple el presupuesto completo
  (píxeles ≤ 1 % sobre RGB 32 en la región, bordes ≤ 4 px
  escritorio / ≤ 6 px móvil, planos ±5 RGB), recomputado aquí.
- **B** — defecto real del candidato, descompuesto por bandas.
- **C** — inherente: dato servido frente a demo del prototipo, o
  suelo del kit medido (kit frente a prototipo re-renderizado con
  el mismo rasterizador) o citado del recibo propietario.

Resultado: **1 A, 15 B, 51 C** sobre las 67. Veredictos frescos:
**72 REQUIERE_REVISION / 66 DIFERENCIA** (detalle-390 pasa con la
remedida fresca de bordes/planos; el resto reproduce 335 a ±0,05
puntos). Ningún FAIL se ha repintado como PASS sin recomputar; la
evidencia de 335 queda intacta e histórica.

## Artefacto único y referencias intocables

- Binario build-once de la base `f73a7b53`: SHA-256
  `724f23dee032f3386a0dc098dd696deed467fb7d3611a153d0ab4404fc04d42c`,
  revisión embebida `f73a7b53a0aa`, perfil release. Recibo
  build-once persistido (`build-once-receipt.json`, SHA-256
  `42fa27b97c88f43c44a8bbef8c629bd54dee6c003ea5c874ec124eb8baf4cb17`,
  `artifact_matches: true`); el binario se copió a
  `/var/mnt/DiscoAgentic/hdb341-bin/hodei-boards`. Build con
  `RUSTC_WRAPPER=` vacío y `CARGO_BUILD_JOBS=2` solo en esta
  corrida (nota de infraestructura `sccache`, no un fallo de
  código). Memoria libre ≥ 20 GiB comprobada antes del build y de
  cada corrida (64 GiB disponibles).
- Referencias: las 138 del kit verificadas por SHA; nunca
  regeneradas desde el candidato. Las 138 capturas candidatas de
  la corrida final se persisten aquí como `<estado>-<ancho>.png`.
- Bundle web por fichero en el campo `bundle` del recibo;
  propietarios y oficinas según la tabla de HDB-335.

## La firma sospechosa: no era la pantalla, era el velo

Los seis estados de ficha daban ~18 % a 1440 y ~6,4 % a 1280 con
cifras casi idénticas, y pasaban a 390. La remedida confirma que
**las capturas de 335 estaban en el estado correcto** (la pestaña
abierta difiere del tablero ~23 %, como las referencias entre sí;
la hoja mide 0,160–0,435 % a escritorio en fase 2 salvo relaciones-1440 (1,048 %)).

La causa es un **velo doble real del candidato (clase B)**:

- La región entregada x=[234,W) incluye la franja de tablero
  visible tras la ficha (226 px a 1440, 66 px a 1280). Esa franja
  difiere en el **95,4 % / 96,5 %** de sus píxeles (bandas en el
  recibo): 226/1206 × 95,4 % ≈ 17,8 puntos del 18 % a 1440.
- Sonda DOM a (300,300) en los siete estados de ficha: la pila
  contiene `.studio-task-backdrop-fill` con
  `rgba(17,27,55,0.34)` — el velo correcto del prototipo
  (`#panel::backdrop{background:#111b3757}`) — **más** una capa
  exterior Tailwind `fixed inset-0 bg-black/25`
  (`oklab(0 0 0 / 0.25)`). Dos velos compuestos oscurecen el fondo.
- El prototipo re-renderizado localmente con el mismo Chromium
  reproduce el kit al **0,0 %** también en la franja
  (`proto-local/`, campo `kit_floor_local_proto`): el suelo del
  kit no explica la diferencia; el color atenuado de la
  referencia sobre blanco (174,177,187) es exactamente el velo
  único, y el del candidato (132,135,145) es el velo doble.
- A 390 la ficha ocupa todo el ancho (sin franja visible), por
  eso pasaba.

Corrección mínima (una pieza compartida): suprimir la capa
`bg-black/25 dark:bg-black/60` del overlay de la ficha solo
cuando `coverFrame` (`studioFrame && panel`); la presentación
panel clásica la usa como único velo y retirarla globalmente
la dejaría sin velo (alcance fijado en la sección siguiente).
Con ella suprimida en ese caso, las seis hojas ya miden
≤ 0,435 % en fase 2 (relaciones-1440 quedaría en su 1,048 %
de dato, clase C separada).

## El único A: detalle-390 y la herencia de la semilla

Detalle-390 medía 0,931 % de píxeles (en tolerancia) pero caía
por bordes/planos **heredados** de HDB-314 (59 px / 32 RGB). Esa
propietaria capturó con su semilla sin alinear: sin la banda de
dependencia cruzada ND-101, la descripción quedaba desplazada
59 px y el punto plano de la banda caía sobre blanco. Con la
semilla alineada de 335/341 (que restaura la dependencia), la
sonda fresca da: rectángulo de banda **exacto** frente al
prototipo re-renderizado (14,796.44,362,45 en ambos a 390;
480,510.75,940,45 en ambos a 1440) y fondo exacto
(255,241,223). Bordes/planos frescos: 0.0 / 0. Veredicto v2 de
detalle-390: REQUIERE_REVISION (0,931 %).

Deuda menor asociada (dentro de presupuesto, no cambia el
veredicto): la banda servida dice «Unknown dependency ND-101»
frente al «Espera a ND-101» del prototipo a todo tamaño.

## B: lista cerrada de correcciones por estado responsable

Sin parches web en esta tarea (misión de medir y clasificar).
Para que el supervisor cree los seguimientos — un ítem por
estado-clase B ya viene en `triage.entries` y en `correcciones`
del recibo:

| Estado(s) | Propietaria | Corrección mínima medida |
|---|---|---|
| conversacion, ejecucion, expediente, responder, detalle, relaciones (1440 y 1280) | HDB-319/317/320/314/318 (panel compartido) | Suprimir el velo `bg-black/25 dark:bg-black/60` duplicado del overlay de la ficha solo cuando `coverFrame` (`studioFrame && panel`); dejar solo `#111b3757` en ese caso y conservar la capa como único velo en la presentación panel clásica. Esperado tras la pieza: región ≤ hoja (0,160–0,435 %) salvo relaciones-1440 (1,048 % de dato). |
| detalle (secundaria) | HDB-314 | Servir la banda de dependencia en español: «Espera a ND-101» en vez de «Unknown dependency ND-101». |
| oscuro (1440, 1280, 390) | HDB-315 | Tematizar la barra superior bajo la clase `.dark` de `<html>` con tokens `--studio-*` (fondo `#1c2537`, ya definido en `.dark .studio-settings-root`), no por `data-theme` (0 ocurrencias en el candidato; `htmlTheme=null` en las sondas): hoy `rgb(255,255,255)` con cuerpo oscuro, en ambos `color-scheme` del contexto; la franja superior aporta ~6,7 de los 7,775 puntos a 1440. Tras el arreglo seguirá DIFERENCIA por dato residual (1,124/1,188/3,122 pts). |

### Correcciones propuestas: alcance fijado para los seguimientos

- **Velo (12 casos de ficha a escritorio).** Suprimir
  `bg-black/25 dark:bg-black/60` **solo cuando `coverFrame`**
  (`studioFrame && panel`); la presentación panel clásica usa
  esa capa como único velo y retirarla globalmente la dejaría
  sin velo. Con eso cerrarían por píxeles 11 de 12 casos
  (relaciones-1440 quedaría en 1,048 % de dato, clase C
  residual).
- **Oscuro (3 tamaños).** La corrección es tematizar el
  topbar bajo la clase `.dark` de `<html>` con tokens
  `--studio-*` (fondo `#1c2537`, ya definido en
  `.dark .studio-settings-root`), **no** `data-theme`
  (0 ocurrencias en el candidato; `htmlTheme=null` en las
  sondas). Tras el arreglo, oscuro seguirá en DIFERENCIA por
  dato residual (1,124/1,188/3,122 pts): el arreglo cierra el
  sub-defecto, no voltea el veredicto.

## C: inherente (51 casos)

Dato servido frente a demo del prototipo, con descomposición
por la propietaria y lectura visual propia de ambas imágenes
(grupo de copia honesto y línea de proyecto en
settings/compacto/oscuro-tras-panel; panel API y catálogo
reales en api/catalogo; siguientes y cápsula servidos en
agents; propuesta sembrada HOD-101 con huella en review/lote;
repo/rama reales sin Ciclo 12 en portfolio/alta; orden y
conjunto multiproyecto en multi; ids cortos y fecha en
adr/sustituir; huella `rev` y conteo de relaciones en
docs/editar; tarjeta de contrato servida en consola; textos
honestos de transporte en sync; etiqueta «Simulación» y raster
de widgets nativos en execution) y suelo del kit donde aplica
(cápsula mono en agents escritorio 1,104 %; textarea en
editar —1,492 % a 390—; catálogo 2,649 % a 390; recipes-390
con suelo citado 3,486 % superior al exceso del candidato).
Cada caso lleva su número decisivo y su puntero en
`classification.json` y en `triage.entries` del recibo. La
franja trasera de diagnóstico-1280 se sostiene con la copia
de ajustes servida tras el panel (bandas persistidas:
x-third-1 5,332 %) y el pase del panel en la región del
propietario (0,713 %, HDB-315).

## Método

- Navegación y semilla: las del arnés de 335 verbatim
  (`_prepare_state335`, `build_seed` más alineaciones declaradas:
  placeholders, dependencias, carpetas de biblioteca, cuerpo
  ADR y propuesta de revisión acuñada por copia). Doble pasada
  determinista: fase 1 sin sondas de borde frescas y fase 2
  final; los porcentajes coinciden a ±0,05 puntos (46 PNG con
  microvariación de antialiasing entre pasadas, ningún veredicto
  cambia salvo detalle-390 por la sonda nueva). Los números
  citados en `classification.json` son de la fase 1; el recibo
  de la fase 2 es el autoritativo.
- Región: x=[234,W) escritorio / x=[0,W) móvil, y=[0,H);
  estados de ficha con recorte de hoja x=[W−980,W) adicional y
  descomposición por bandas en todos los casos.
- Bordes/planos: heredados declarados de la propietaria (como
  en 335), salvo detalle, remedidos frescos por sonda DOM
  frente al prototipo re-renderizado localmente (declarado por
  caso en `edge_flat_source`).
- Suelo del kit: seis estados de ficha re-renderizados
  localmente desde el HTML del kit en el mismo Chromium
  (`proto-local/`, 18 PNG persistidos); el resto, citado de
  `visual.same_rasterizer_kit_vs_local` de cada propietaria
  con puntero por caso, sin re-medir en silencio.
- Verificación endurecida: `--verify` re-deriva el % de
  píxeles (>32) de las 138 capturas persistidas contra el kit
  y lo compara con el `pct_over_threshold` grabado por caso
  (tolerancia declarada ±0,001 pp por el redondeo a 3
  decimales; también `pixels_over`/`region_pixels` exactos y
  la condición necesaria `REQUIERE_REVISION` ⇒ píxeles
  ≤ 1 %), y re-deriva aritméticamente los bordes/planos
  frescos de detalle desde las sondas persistidas;
  `--self-test` prueba un `pct` manipulado en copia temporal
  siendo cazado. Queda como endurecimiento futuro
  re-ejecutar las sondas DOM en la verificación y re-derivar
  los bordes/planos heredados de las propietarias, que hoy se
  citan declarados por caso.

## Persistido y no persistido

Persistido: las 138 capturas candidatas de la fase 2, los 18
renders locales del prototipo, 24 recortes comparativos de
inspección en `diffs/` (referencia sobre candidato, recortados
a la caja de valores atípicos y el inferior de docs-390),
`classification.json`, `receipt.json`, `build-once-receipt.json`
y `verdict-table.md`. No se persisten las capturas de la fase 1
(remedida intermedia idéntica a ±0,05 puntos) ni renders del
prototipo de estados que no son de ficha: su suelo se cita del
recibo propietario con puntero, no se finge cobertura propia.

## Veredicto y verificación

Veredicto computado: **FAIL** (bloqueado) — los 15 B siguen
abiertos y 51 C siguen sobre presupuesto frente al kit; este
triaje no repinta ninguno. Con las dos piezas B cerradas
(velo y topbar), los 12 casos de velo desktop pasarían a su
hoja (≤1 % salvo relaciones-1440 de dato) y oscuro a su resto
de copia (dato).

```bash
python3 compat/runner/hdb341_receipt.py --self-test
python3 compat/runner/hdb341_receipt.py --verify compat/evidence/hdb-341/receipt.json
HDB341_BUILD_ONCE=compat/evidence/hdb-341/build-once-receipt.json \
  python3 compat/runner/hdb341_receipt.py --binary /var/mnt/DiscoAgentic/hdb341-bin/hodei-boards
```

NOT_RUN de esta tarea: ninguno en la remedida. La corrección
del velo y de la topbar queda como seguimientos del supervisor
(ver arriba); ningún servidor de esta corrida sigue vivo.
