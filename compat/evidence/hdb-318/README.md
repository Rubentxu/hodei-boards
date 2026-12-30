# HDB-318 — Flujo de dependencias y Relaciones entre proyectos (R9-09)

Evidencia de la entrega R9-09 sobre el kit R9 compartido (138 referencias
únicas; filas Visual R9-09: `flujo-relaciones-*.png`, 6 casos). El arnés
es `compat/runner/hdb318_receipt.py` (extiende la familia 317/314/309/308);
el recibo es `receipt.json` (SHA-256 del fichero
`12827d50b2689f85…` en la última corrida; el campo `receipt_sha256` es su
autohash interno). Verificación: `--verify` e `--self-test` en verde
(assertiones offline: recibo forjado, referencia sustituida, región y
rebanadas reconciliadas). Veredictos separados: **integridad del arnés
PASS** (salida 0), **producto FAIL** registrado — dos casos por encima del
1 % con la causa medida por elemento en `element_slices`. Sin
`--strict-product` el proceso sale 0 con integridad PASS, como en HDB-317.

## Qué se entrega

- **Vista Flujo** (`StudioFlow.tsx`, parche `0056`): ruta de dependencias
  con nodos (requisitos, tarea seleccionada, dependientes), conectores,
  píldora de espera/disponibilidad calculada sobre el corpus real del
  workspace (endpoint de tareas de cada proyecto, sin segundo motor de
  grafo), listas de tareas con dependencias y trabajo independiente, y
  diálogo «Vincular» que guarda por el endpoint del proyecto propietario.
- **Pestaña Relaciones** completa (parches `0057`–`0064`): tarea principal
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

## Tabla estado × tamaño (corrida 1; la 2 coincide, determinismo PASS)

| Caso | Veredicto | % >32 RGB | Borde máx (tol.) | Plano máx |
|---|---|---:|---:|---:|
| flujo 1440×900 | REQUIERE_REVISION | 0,903 | 0,66 (4) | 0 |
| flujo 1280×720 | REQUIERE_REVISION | 0,946 | 0,33 (4) | 0 |
| flujo 390×844 | REQUIERE_REVISION | 0,992 | 0,33 (6) | 0 |
| relaciones 1440×900 | DIFERENCIA | 1,325 | 0,23 (4) | 0 |
| relaciones 1280×720 | REQUIERE_REVISION | 0,591 | 0,23 (4) | 0 |
| relaciones 390×844 | DIFERENCIA | 3,549 | 18,81 (6) | 0 |

Rebanadas (px sobre el umbral, corrida 1): flujo 1440 — ruta 1915, listas
vinculadas 3079, independientes 3943, nodos 214/214/401, marco 148, resto 0.
Relaciones 1440 — depende 2735, documentos 7523, título 1359, referencias 2.
Relaciones 390 — depende 3672, documentos 6579, título 1359. Las sumas
cierran con el total de la región (resto 0 en los seis casos).

## Recorridos (navegador real contra el binario Rust; respaldo por recorrido)

1. **relaciones_link (PASS)** — En Relaciones de HOD-101, ND-101 figura
   marcado; se desmarca y guarda: solo cambia el fichero de HOD-101
   (hashes de todas las tareas de HOD y ND; diff de frontmatter:
   `dependencies` y `updated_date`), CLI: HOD-101 sin dependencias y ND-101
   sin dependencias. Se revincula: CLI HOD-101 `[ND-101]`, solo ese fichero
   cambia. Extremo inverso por CLI multiproyecto: `portfolio list
   --source <hod> --source <nd> --json` resuelve ambos extremos (exit 0).
   Elección de elegibilidad por CLI en ambos proyectos y por API:
   HOD-101 `isBlocked=true`, `hiddenOrMissingDependencies=1` (su corpus de
   un proyecto no ve ND-101; nunca lo nombra como bloqueante visible),
   ND-101 `isReady=true` en su corpus. La explicación cruzada la dan el
   portfolio y la propia vista Flujo («Espera a ND-101»).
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
   rechazado («"ND-101" is ambiguous…»), cero ficheros cambian.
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
incluye el test nuevo de prefijos distintos) y manifiesto del bundle
(`capability-traversal.txt`, 64 parches, `all_match: true`).

## Excepciones propuestas (revisión independiente)

- **EXC-318-0 (título, heredada):** la píldora «Revisión <sha[:8]>» frente
  a «Revisión 1» (1359 px en relaciones). Sin contador de revisiones en el
  producto.
- **EXC-318-1 (nodos de flujo):** «Pendiente» frente a «Por hacer» y el
  nodo posterior HOD-104.1 (subtarea punteada de Rust) frente a HOD-116.
- **EXC-318-2 (documentos):** identificadores `doc-1`/`decision-1` de Rust
  frente a `HOD-DOC-1`/`HOD-ADR-4`/`HOD-DOC-5` del prototipo, y orden
  fusionado por fecha/id frente a la secuencia de la semilla (7523 px a
  1440; a 390 además el fieldset mide 18,81 px menos porque las etiquetas
  cortas envuelven menos líneas).
- **EXC-318-3 (depende, filas 4–5):** la subtarea HOD-104.1 ocupa la cuarta
  fila visible frente al plano HOD-105 del prototipo (orden real del corpus).
- **EXC-318-4 (tarea principal):** el selector se muestra deshabilitado con
  el valor actual; Rust no edita el padre por el payload de edición (los
  ids punteados codifican el padre). Su caja y valor coinciden.
- **EXC-318-5 (bajo el pliegue):** el resto de listas, el textarea de
  referencias a 1440 y el control «Adjuntar archivo local» del prototipo
  (sin endpoint de adjuntos de tarea; es del expediente R9-11) quedan fuera
  de la región entregada; a 390 la ausencia del bloque de adjuntar deja el
  pie 94 px por encima (fuera de la región, sin veredicto).

## NOT_RUN y riesgos

- Lector de pantalla real: NOT_RUN (sin SR en el entorno; evidencia de
  foco/teclado/ARIA en `keyboard_preserve`).
- Vínculo cruzado escrito desde CLI/MCP de un solo proyecto: NOT_RUN por
  diseño — el corpus de validación ampliado es el del workspace servido;
  la CLI en un directorio de proyecto sigue resolviendo solo dentro de ese
  proyecto (y la igualdad de prefijos ya no lo confunde con autodependencia).
- Adjuntar archivo local y propuestas: fuera de alcance (R9-11/R9-20);
  «Ir al agente» declara R9-18 sin salir del flujo.
- Riesgo principal: la elegibilidad de un proyecto cuenta lo cruzado como
  oculto (nunca nombra el bloqueante); solo las superficies de workspace
  (Flujo, portfolio) resuelven el extremo inverso. Declarado y medido en
  el recorrido 1.
