# HDB-319 — R9-10 Conversación: pestaña de la ficha y cola Preguntas

Veredictos separados, como en HDB-314/317/318:

| Veredicto | Valor | Qué exige |
| --- | --- | --- |
| Integridad del arnés | **PASS** | 138/138 referencias verificadas por SHA-256 contra `Visual.csv` (0 alteradas, 0 ausentes); semilla CLI sin discrepancias en ambas corridas (16 tareas); determinismo run1/run2 en los 9 casos (Δpct = 0,000 en todos); recorridos ejecutados sin errores de página; aislamiento (memoria de la persona intacta, `git status` fuera de evidencia sin cambios, workdir temporal retirado). |
| Producto (numérico R9-10) | **PASS** | Las 9 regiones entregadas dentro de tolerancia en dos corridas: bordes ≤ 4 px CSS (≤ 6 en móvil; máximo medido 0,0), colores planos ±5 RGB (máximo medido 0) y ≤ 1 % de píxeles con diferencia máxima RGB > 32 (máximo medido 0,475 %). |

El `receipt.json` (con su `receipt_sha256` recomputable) lleva además
los landmarks del prototipo renderizado localmente, el manifiesto de
referencias y el volcado API+CLI del estado de conversación sembrado.
La salida del focal está en `capability-traversal.txt` (1 passed; el
conteo de parches del manifiesto pasa a 70).

## Regiones entregadas (AC4/AC5)

- `conversacion`: la hoja ancha con la pestaña Conversación activa
  sobre HOD-101 (sin preguntas ni comentarios todavía) —
  x=[W−980, W), y=[0, H) en escritorio; x=[0, W) en móvil.
- `responder`: la misma hoja sobre HOD-103 (una pregunta pendiente
  con su panel de respuesta y la casilla de promoción).
- `feedback`: el workspace de la cola Preguntas a la derecha del
  rail — x=[234, W) en escritorio; x=[0, W) en móvil. El rail es
  R9-02 y queda fuera de la región.

| Estado | Tamaño | % >32 | Píxeles | Región (px) | Bordes máx | Planos máx |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| conversacion | 1440×900 | 0,152 % | 1 343 | 882 000 | 0,0 px | 0 |
| responder | 1440×900 | 0,178 % | 1 567 | 882 000 | 0,0 px | 0 |
| feedback | 1440×900 | 0,014 % | 148 | 1 085 400 | 0,0 px | 0 |
| conversacion | 1280×720 | 0,190 % | 1 342 | 705 600 | 0,0 px | 0 |
| responder | 1280×720 | 0,222 % | 1 566 | 705 600 | 0,0 px | 0 |
| feedback | 1280×720 | 0,020 % | 148 | 753 120 | 0,0 px | 0 |
| conversacion | 390×844 | 0,408 % | 1 342 | 329 160 | 0,0 px | 0 |
| responder | 390×844 | 0,475 % | 1 564 | 329 160 | 0,0 px | 0 |
| feedback | 390×844 | 0,045 % | 148 | 329 160 | 0,0 px | 0 |

En 1280×720 y 390×844 el candidato deja `comentario_label` y
`comentario` (y en móvil también el pie) bajo el borde inferior de la
captura: están fuera de la región entregada y el inventario de
controles los declara fuera de región, no recortados (la hoja hace
scroll; el pie es `sticky`). Sin controles ausentes en ningún caso.

### Descomposición por elemento (element_slices)

Cada píxel sobre el umbral se atribuye al primer rect del prototipo
que lo contiene, en orden de grupos; grupos + resto reconcilian
exacto con el total de la región en los 9 casos (resto medido = 0 en
todos). Lo medido:

- `conversacion`: el slice `meta` concentra 1 340 de ~1 342 px en los
  tres tamaños — es la píldora «Revisión <sha256[:8]>» frente al
  «Revisión 1» del prototipo (excepción 2). Residuales: `pie` 2–3 px.
- `responder`: `meta` 1 411 px (la misma píldora sobre otra huella;
  +71 px frente a conversacion por los glifos distintos de la huella
  en la misma fila, medido como residual del grupo) y `promocion`
  153 px constantes en los tres tamaños (render de la casilla nativa
  de 18×18 con posición ya coincidente a 0,0 px de borde). Ambos
  dentro de tolerancia sin excepción propia.
- `feedback`: el slice `barra` concentra los 148 px de cada tamaño —
  la píldora «Modo local» frente a «Demo local» de la barra superior
  (excepción 3), con el resto de la barra idéntico.

### Mismo rasterizador (kit vs prototipo local)

Renderizando el HTML del kit en este mismo Chromium, la diferencia
contra las PNG del kit dentro de cada región es 0 píxeles salvo
`responder-1440` (1 px). La fuente Inter servida y la del prototipo
son la misma familia; el coste que queda en las regiones es del
candidato, no del rasterizador.

## Recorridos reales (navegador contra el binario Rust)

Todos con ratón/teclado sobre la copia de laboratorio; cada escritura
se relee en disco (SHA-256 y texto crudo del fichero de tarea),
por CLI (`task view --json` / `decision view --json`, campo a campo)
y, donde aplica, por MCP (`task_view` por stdio). El detalle completo
de cada uno va en `journeys` del recibo.

| Recorrido | Resultado | Prueba |
| --- | --- | --- |
| `preguntar_y_contador` | PASS | HOD-101 sin preguntas → «Nueva pregunta» + Guardar → CLI: Q1 con el texto, autora Ilargia, sin respuesta; el fichero gana la línea `> ¿Qué destino…?`; HOD-103 intacta (mismo SHA); al reabrir, la pestaña muestra «Conversación •» y el rail «Preguntas 2». |
| `negativo_cancelar_mantiene_abierta` | PASS | Respuesta tecleada en HOD-103 → Escape (borrador conservado en la pestaña al reabrir, pregunta sigue abierta) → Descartar confirmado (borrador limpio, pregunta abierta, SHA del fichero idéntico, contador intacto). |
| `responder_y_promover_desde_cola` | PASS | Cola Preguntas con ambas tarjetas → Responder abre la ficha en Conversación → respuesta + casilla «Crear decisión…» + Guardar → CLI: respuesta de Ilargia y `decisionId: decision-2`; `decision view` devuelve la decisión con título = la pregunta y cuerpo = la respuesta; en disco solo cambian el fichero de HOD-103 (gana `Decision: decision-2`) y el nuevo fichero de la decisión (árbol completo comparado, sin borrados); MCP contiene respuesta y enlace. Al reabrir se lee «Decisión vinculada · decision-2» y el punto de HOD-103 desaparece. |
| `negativo_concurrencia_409` | PASS | Con el panel de respuesta abierto y texto tecleado, la CLI responde la misma pregunta → Guardar responde 409 `TASK_CHANGED`: la hoja muestra «La versión guardada cambió. Se conserva tu edición.», el texto tecleado sigue en el textarea y la respuesta de la CLI no se sobrescribe ni tras Descartar. |
| `ultima_pregunta_contador_cero` | PASS | Nueva pregunta en HOD-101 (contador «1») → respuesta y comentario en el mismo Guardar → CLI: Q2 respondida sin decisión y comentario de Ilargia; al reabrir no hay punto en la pestaña ni casilla en el rail («Preguntas» a secas); la cola muestra «No hay elementos pendientes» y el tablero conserva el contexto (HOD-101 reabrible). |
| `pestana_expediente_reservada` | PASS | Expediente sigue siendo el slot nombrado R9-11; el antiguo slot de Conversación ya no existe. |
| `fallback_clasico` | PASS | Sin preferencia Studio no aparece ni la raíz Studio ni la hoja nueva. |

### Negativos directos de API (tras los recorridos)

| Intento | Respuesta real medida |
| --- | --- |
| Segunda respuesta sobre la pregunta ya respondida (PUT sin revisión) | HTTP 400 `{"error":"Question Q1 already has an answer."}`; la respuesta registrada no cambia. |
| Promoción repetida (`promote-answer` otra vez) | HTTP 200 con la misma `decision-2`; el directorio de decisiones no gana ningún fichero. |
| Actualización con revisión obsoleta (`expectedRevision` a cero) | HTTP 409 `TASK_CHANGED` («Task HOD-103 has changed…»). |

Es decir: la concurrencia real la cortan el servidor y la revisión —
la segunda respuesta se rechaza, la promoción repetida es idempotente
y el guardado con revisión vieja encuentra 409 sin borrar el texto.
No hizo falta ninguna corrección en servidor: el contrato ya protegía
(AC3 sin simulación en cliente).

## Superficie (parches `0066`–`0070`)

La pila web crece a 70 parches (`all_match: true`, conteo del focal
actualizado y salida persistida). Sin paquetes nuevos.

- `0066` — Pestaña Conversación: cola de preguntas pendientes con
  contador en la pestaña, panel de respuesta por pregunta, casilla
  de promoción, «Nueva pregunta», mensajes (comentarios) y
  «Decisión vinculada» en las ya promovidas. Los borradores viajan
  con el Guardar de la hoja y cada pieza se escribe con
  `persistTaskUpdates` (revisión comprobada), limpiándose solo tras
  guardar; el borrador por Escape entra en el mismo buffer de la
  ficha. Sin preferencia Studio, la vista clásica conserva su
  sección de preguntas intacta.
- `0067` — Cola Preguntas de Studio: con el filtro `needsFeedback`,
  tarjetas por tarea con preguntas abiertas (identificador, título,
  textos pendientes) y «Responder», que abre la ficha en
  Conversación por la dirección `needsFeedback` ya existente.
- `0068`/`0069` — Correcciones medidas: casilla de promoción en
  flujo (no flex) con su margen completo de 3 px —la etiqueta
  quedaba 3 px corta y desplazaba el resto de la hoja— y salto de
  línea de «Responder» en móvil dentro de la cola.
- `0070` — La casilla de contador del rail de Studio deja de
  pintarse a cero, como en el `nav()` del prototipo (solo Studio;
  el clásico no se toca).

Contratos Rust: reutilizados tal cual, sin crear sistema paralelo.
Preguntar/responder/comentar ya eran escrituras de tarea con
revisión (`askQuestion`, `answerQuestion`, `commentsAppend`) y la
promoción ya existía (`promote-answer`, idempotente con enlace
`decisionId` en la pregunta). No faltaba ningún contrato mínimo que
implementar en servidor; lo nuevo es solo cableado web.

Nuevos `data-testid`: `studio-question-*`, `studio-answer-*`,
`studio-promote-*`, `studio-new-question`, `studio-new-comment`,
`studio-feedback-card-*` y `studio-feedback-responder-*`.

## Excepciones propuestas (revisión independiente)

1. Regiones entregadas = la hoja con Conversación activa
   (`conversacion`/`responder`, R9-10) y el workspace de Preguntas
   (`feedback`, R9-10 cola). El rail es R9-02 y queda fuera; la barra
   superior entra en la región `feedback` y su coste se mide en el
   slice `barra` (excepción 3). La pestaña Expediente (R9-11) sigue
   siendo slot nombrado y «Proponer cambio» queda reservado a R9-20
   como en HDB-314.
2. Píldora de revisión (misma excepción que HDB-314/317): el producto
   no almacena un contador de revisiones; la hoja muestra «Revisión
   `<sha256[:8]>`» con la huella real del fichero frente al «Revisión
   1» del prototipo. Coste medido en el slice `meta` (~1 340 px).
3. Píldora de ámbito de la barra superior: «Modo local» (candidato,
   HDB-310) frente a «Demo local» (prototipo) dentro de la región
   `feedback`. Coste medido: 148 px en el slice `barra` en los tres
   tamaños; el resto de la barra coincide.
4. «Decisión vinculada» muestra el ID de la decisión (`decision-N`)
   en vez de su título: el payload de la tarea no trae el título y el
   estado ya-respondido-promovido no tiene fila en `Visual.csv`; el
   enlace verificable por CLI es el ID. Sin coste en las regiones
   entregadas.
5. Lector de pantalla real: NOT_RUN (sin lector de pantalla en el
   entorno; queda la evidencia de foco, teclado y ARIA de los
   recorridos).
6. Pintura del anillo de foco: NOT_RUN como afirmación pixel; la
   regla `:focus-visible` heredada no se aserta en raster.

Además de las excepciones, quedan dos residuales medidos dentro de
tolerancia y sin excepción propia: en `responder`, el slice `meta`
supera en 71 px al de `conversacion` (otros glifos de la huella en la
misma píldora) y el slice `promocion` aporta 153 px constantes (el
render de la casilla nativa con borde ya coincidente a 0,0 px).

## NOT_RUN

- Lector de pantalla real (sin SR en el entorno; evidencia de
  foco/teclado/ARIA en journeys).
- Pintura del anillo de foco (regla heredada, sin afirmación pixel).
- Conversación en modo creación: los campos quedan deshabilitados
  hasta que la tarea existe (sin contrato de creación con pregunta).
- Sección clásica de preguntas fuera de Studio: intacta (sin
  preferencia Studio), no reejercitada más allá del fallback sin
  Studio.
- Expediente (R9-11): slot reservado nombrado, fuera de alcance.
- Propuestas: reservado a R9-20 (sin endpoint de lista; el botón
  declara el alcance).

## Riesgos

- El guardado de Conversación es secuencial por pieza (respuesta,
  promoción, pregunta, comentario) con revisión comprobada en cada
  escritura: si un paso falla tras guardar otros, los guardados
  quedan y los borradores restantes se conservan en el panel;
  reintentar no duplica (la respuesta guardada no se reenvía y la
  promoción repetida devuelve la misma decisión, medido en negativos
  API).
- El autor de preguntas, respuestas y comentarios es el actor local
  almacenado (`hodei-local-actor`, «local» por defecto): la etiqueta
  «Añadir comentario como \<actor\>» lo declara antes de guardar.
- El borrador por Escape vive en la pestaña (mapa en memoria, como
  el buffer de la ficha de HDB-314): recargar la página lo pierde.
- El veredicto numérico se lee junto a `element_slices`: cualquier
  exceso sobre el 1 % queda descompuesto por elemento (grupos +
  resto reconciliado) y las excepciones acotan su causa medida. La
  revisión independiente debe aceptar o rechazar cada excepción.

## Comandos de reproducción

```bash
CARGO_BUILD_JOBS=2 cargo build --release --target x86_64-unknown-linux-gnu -j2 -p hodei-boards

python3 compat/runner/hdb319_receipt.py --self-test
python3 compat/runner/hdb319_receipt.py \
  --binary /abs/path/to/hodei-boards \
  --kit /abs/path/to/Hodei-Boards-Studio-R9
python3 compat/runner/hdb319_receipt.py --verify compat/evidence/hdb-319/receipt.json

# y el focal persistido:
CARGO_BUILD_JOBS=2 cargo test -p hodei-boards --test capability_traversal \
  s24_studio_continuity_52_catalog_and_negative_controls -j2
```

Sin `--kit`, el arnés usa `HDB319_KIT` o `/tmp/muse-r9-hdb319`. El
binario por defecto se resuelve desde el directorio de targets de
Cargo. El kit no se copia al repositorio: las referencias permanecen
en el ZIP de la raíz del workspace y `SHA256SUMS` las fija.


