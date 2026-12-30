# HDB-318 — Flujo de dependencias y Relaciones entre proyectos (R9-09)

Evidencia de la entrega R9-09 sobre el kit R9 compartido (138 referencias
únicas; filas Visual R9-09: `flujo-relaciones-*.png`, 6 casos). El arnés
es `compat/runner/hdb318_receipt.py` (extiende la familia 317/314/309/308);
el recibo es `receipt.json` (SHA-256 del fichero
`43bf6ed7085060ab…` en la última corrida; el campo `receipt_sha256` es su
autohash interno). Verificación: `--verify` e `--self-test` en verde
(assertiones offline: recibo forjado, referencia sustituida, región y
rebanadas reconciliadas). Veredictos separados: **integridad del arnés
PASS** (salida 0), **producto FAIL** registrado — dos casos por encima del
1 % con la causa medida por elemento en `element_slices`. Sin
`--strict-product` el proceso sale 0 con integridad PASS, como en HDB-317.
La corrección posterior a la revisión independiente (parche `0065` y
mensaje de destino ambiguo con su conteo) se midió re-ejecutando el
arnés completo: la tabla y las rebanadas de abajo son los números
finales, y las medidas anteriores a esa corrección se citan como tales
donde se comparan.

## Qué se entrega

- **Vista Flujo** (`StudioFlow.tsx`, parche `0056`): ruta de dependencias
  con nodos (requisitos, tarea seleccionada, dependientes), conectores,
  píldora de espera/disponibilidad calculada sobre el corpus real del
  workspace (endpoint de tareas de cada proyecto, sin segundo motor de
  grafo), listas de tareas con dependencias y trabajo independiente, y
  diálogo «Vincular» que guarda por el endpoint del proyecto propietario.
- **Pestaña Relaciones** completa (parches `0057`–`0065`): tarea principal
  mostrada, subtareas (existente), «Depende de · todos los proyectos» con
  claves de origen/destino, documentos y decisiones enlazados y referencias
  por línea — sobre el mismo estado de formulario y guardado con revisión
  comprobada de HDB-314. `references`/`documentation` solo viajan en el
  payload cuando la pestaña los cambió.
- **Rust** (autoridad de validación): la igualdad de IDs ya no confunde
  prefijos distintos (`ND-101` ≠ `HOD-101`; antes el número igual bastaba y
  el vínculo cruzado se rechazaba como autodependencia), `resolve_dependencies`
  nombra la ambigüedad con los candidatos, y el servidor workspace valida
  las dependencias contra la unión de los proyectos hermanos (solo perfil
  local; el gate hosted sigue en el corpus propio). La API acepta además
  `documentation` en PUT/POST (antes se descartaba en silencio).
- **Completado de semilla**: el constructor R9-01 no importó las
  dependencias cruzadas de la semilla (mapa HDB-308: alcance R9-09). Antes
  de cada corrida de captura, el arnés establece por la API del candidato
  `HOD-101 → ND-101` y `HOD-102 → PK-101` (registro `seed_completion` en el
  recibo, verificado por CLI). La prueba conductual del vínculo es el
  recorrido que lo desvincula y revincula desde Relaciones.

## Regiones entregadas y método

- Flujo: superficie del tablero a la derecha del rail (escritorio
  `x=[234,W)`; móvil completo), `y=[0,H)`.
- Relaciones: la hoja ancha con la pestaña activa (escritorio
  `x=[W-980,W)`; móvil completo), como en HDB-314/317.
- Bandas y rebanadas por elemento desde landmarks DOM del prototipo
  renderizado localmente en el mismo Chromium (mismo rasterizador: 0 px
  sobre el umbral frente al kit en los 6 casos). Los bordes solo veredictan
  sobre landmarks que intersectan la región entregada (AC5); los rects bajo
  el pliegue quedan registrados en `edge_deltas`/`control_inventory`.

## Tabla estado × tamaño (corrida 1; la 2 coincide en veredicto, determinismo PASS)

| Caso | Veredicto | % >32 RGB | Borde máx (tol.) | Plano máx |
|---|---|---:|---:|---:|
| flujo 1440×900 | REQUIERE_REVISION | 0,217 | 0 (4) | 0 |
| flujo 1280×720 | REQUIERE_REVISION | 0,195 | 0 (4) | 0 |
| flujo 390×844 | REQUIERE_REVISION | 0,205 | 0 (6) | 0 |
| relaciones 1440×900 | DIFERENCIA | 1,042 | 0 (4) | 0 |
| relaciones 1280×720 | REQUIERE_REVISION | 0,390 | 0 (4) | 0 |
| relaciones 390×844 | DIFERENCIA | 2,039 | 18,58 (6) | 0 |

Rebanadas (px sobre el umbral, corrida 1): flujo 1440 — ruta 98, listas
vinculadas 1278, independientes 0, nodos 214/214/401, marco 148, resto 0.
Relaciones 1440 — depende 1364, documentos 6440, título 1385, referencias 2.
Relaciones 390 — depende 0, documentos 5328, título 1385. Las sumas
cierran con el total de la región (resto 0 en los seis casos). A 1280 el
grupo documentos mide 2 px: caen en la banda donde el pie fijo cubre el
borde inferior del fieldset en ambas capturas (su rect se recorta a la
región); el grupo pie mide 0 por la atribución por máscara y el total
reconcilia sin doble conteo. El título varía entre corridas (la píldora
muestra la huella del fichero tras el completado por API de cada
corrida): deltas de determinismo de 0,015–0,041 en relaciones, con el
mismo veredicto en las dos corridas.

## Recorridos (navegador real contra el binario Rust; respaldo por recorrido)

1. **relaciones_link (PASS)** — En Relaciones de HOD-101, ND-101 figura
   marcado; se desmarca y guarda: solo cambia el fichero de HOD-101
   (hashes de todas las tareas de HOD y ND; diff de frontmatter:
   `dependencies` y `updated_date`), CLI: HOD-101 sin dependencias y ND-101
   sin dependencias. Se revincula: CLI HOD-101 `[ND-101]`, solo ese fichero
   cambia. Extremo inverso por CLI multiproyecto: `portfolio list
   --source <hod> --source <nd> --json` devuelve ambos extremos como
   entradas (exit 0), pero no resuelve el enlace como bloqueante: la
   entrada persistida de HOD-101 lleva su dependencia en estado
   `not-in-authorized-slice`, con `transitiveBlockerKeys=[]` y
   `transitiveUnknownCount=1`. La explicación cruzada visible la da la
   vista Flujo («Espera a ND-101»).
   Elección de elegibilidad por CLI en ambos proyectos y por API:
   HOD-101 `isBlocked=true`, `hiddenOrMissingDependencies=1` (su corpus de
   un proyecto no ve ND-101; nunca lo nombra como bloqueante visible),
   ND-101 `isReady=true` en su corpus. El criterio «explicación de
   elegibilidad por CLI» queda así parcialmente cumplido: la CLI da el
   conteo (1 oculto) pero nunca nombra el bloqueante.
2. **flujo_dialog_cycle (PASS)** — Foco en ND-101 desde el nodo, Vincular,
   marcar HOD-101 y guardar: el servidor rechaza («These dependencies
   would create a cycle: ND-101 -> HOD-101 -> ND-101»), el diálogo queda
   abierto con el error, cero ficheros cambian, ambos extremos por CLI
   intactos; al cerrar, el proyecto sigue siendo HOD y el foco sigue en ND-101.
3. **relaciones_cycle (PASS)** — Lo mismo desde la pestaña Relaciones de
   ND-101 en su proyecto: rechazo real del servidor en la hoja, cero
   mutación, descarte explícito posterior.
4. **flujo_dialog_positive (PASS)** — Vincular añade HOD-102 a HOD-101 y
   luego lo retira; cada guardado cambia solo el fichero de HOD-101 y la
   CLI muestra `[ND-101, HOD-102]` y después `[ND-101]`.
5. **ambiguous_duplicate (PASS)** — Con un segundo fichero ND-101 plantado
   en la copia desechable, el diálogo muestra dos filas ND-101 y guardar es
   rechazado («"ND-101" is ambiguous: it matches ND-101 (2 files)»), cero
   ficheros cambian.
6. **keyboard_preserve (PASS)** — Tab: Vincular → nodo ND-101 → nodo centro
   → nodo posterior; Shift+Tab vuelve; Enter abre la ficha de HOD-101;
   Escape cierra y el foco regresa al nodo centro con el proyecto HOD
   intacto. Después: Shift+Tab al nodo ND-101, Enter lo convierte en centro
   (foco al centro), Enter abre su ficha en el proyecto ND (navegación
   completa al proyecto propietario); cerrar y volver (`goBack`) regresa a
   `/projects/hod/board`.

Negativos directos por API (sin mutación, hashes idénticos): ciclo
ND-101→HOD-101 (400), destino ambiguo `101` a secas (400: coincide con
HOD-101, ND-101 y PK-101), destino inexistente `ND-999` (400).

Focales persistidos: identidad/resolución (`backlog-identity-focal.txt`,
incluye el test nuevo de prefijos distintos), conteo en el mensaje de
destino ambiguo (`dependency-ambiguous-focal.txt`, dos tests de
`resolve_dependencies`) y manifiesto del bundle
(`capability-traversal.txt`, focal s24, 65 parches, `all_match: true`).

## Excepciones propuestas (revisión independiente)

- **EXC-318-0 (título, heredada):** la píldora «Revisión <sha[:8]>» frente
  a «Revisión 1» (1385 px en relaciones en la corrida 1 final; varía por
  corrida con la huella). Sin contador de revisiones en el producto.
- **EXC-318-1 (nodos de flujo):** «Pendiente» frente a «Por hacer» y el
  nodo posterior HOD-104.1 (subtarea punteada de Rust) frente a HOD-116.
  El desplazamiento de 1 px de los encabezados de lista y su primera fila
  en flujo-1440 (5477 px antes de la corrección) quedó corregido por el
  parche `0065` (titulares a 16 px/1.48 como el `h3` del prototipo):
  independientes mide 0 y los rects coinciden (0,00 px). Resta en
  vinculadas el botón de la tercera posición por el mismo dato
  (HOD-104.1 frente a HOD-116; 1236 px a 1440, residual 42 px).
- **EXC-318-2 (documentos):** identificadores `doc-1`/`decision-1` de Rust
  frente a `HOD-DOC-1`/`HOD-ADR-4`/`HOD-DOC-5` del prototipo, y orden
  fusionado por fecha/id frente a la secuencia de la semilla (6440 px a
  1440 tras descontar EXC-318-6; a 390 además el fieldset mide 18,58 px
  menos porque las etiquetas cortas envuelven menos líneas).
- **EXC-318-3 (depende, dato):** la subtarea HOD-104.1 ocupa la cuarta
  fila visible frente al plano HOD-105 del prototipo (orden real del
  corpus; 1364 px a 1440 y a 1280 tras descontar EXC-318-6; a 390 esa
  fila no está entre las visibles y depende mide 0).
- **EXC-318-6 (depende/documentos, presentación corregida):** la leyenda
  de los fieldsets quedaba 2 px a la izquierda del prototipo (x494 frente
  a x496 a 1440; x28 frente a x30 a 390) por el `padding: 0` del preflight,
  y su interlineado 19 px desplazaba las primeras filas a 390. Medido
  antes/después: depende 2735 → 1364 px a 1440/1280 (componente de
  presentación 1371 px) y 3672 → 0 px a 390; documentos 7523 → 6440 px a
  1440 y 6579 → 5328 px a 390. Corregido por el parche `0065`
  (`padding-inline: 2px` e interlineado heredado 1.48 en la leyenda),
  sin residual.
- **EXC-318-4 (tarea principal):** el selector se muestra deshabilitado con
  el valor actual; Rust no edita el padre por el payload de edición (los
  ids punteados codifican el padre). Su caja y valor coinciden.
- **EXC-318-5 (bajo el pliegue):** el resto de listas, el textarea de
  referencias a 1440 y el control «Adjuntar archivo local» del prototipo
  (sin endpoint de adjuntos de tarea; es del expediente R9-11) quedan fuera
  de la región entregada; a 390 la ausencia del bloque de adjuntar deja el
  pie 98,42 px por encima (`edge_deltas` foot dy=98,42; fuera de la
  región, sin veredicto).

## NOT_RUN y riesgos

- Lector de pantalla real: NOT_RUN (sin SR en el entorno; evidencia de
  foco/teclado/ARIA en `keyboard_preserve`). La pintura del anillo de
  foco no se aserta (solo `document.activeElement`): el recorrido de
  teclado afirma la identidad del elemento con foco, no el anillo visible.
- Vínculo cruzado escrito desde CLI/MCP de un solo proyecto: NOT_RUN por
  diseño — el corpus de validación ampliado es el del workspace servido;
  la CLI en un directorio de proyecto sigue resolviendo solo dentro de ese
  proyecto (y la igualdad de prefijos ya no lo confunde con autodependencia).
- Adjuntar archivo local y propuestas: fuera de alcance (R9-11/R9-20);
  «Ir al agente» declara R9-18 sin salir del flujo.
- Riesgo principal: la elegibilidad cuenta lo cruzado como oculto (nunca
  nombra el bloqueante), y ni el portfolio lo resuelve como bloqueante
  (HOD-101 queda `not-in-authorized-slice` con `transitiveUnknownCount=1`);
  solo la vista Flujo lo explica en pantalla. Declarado y medido en el
  recorrido 1; el criterio de explicación de elegibilidad por CLI queda
  parcialmente cumplido.
