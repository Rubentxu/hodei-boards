# HDB-326 — R9-14 Decisiones, origen y sustitución (evidencia)

Página **Decisiones** del marco Studio sobre la copia `workspace`
de laboratorio, servida por el binario Rust, con el ciclo completo
de revisión de decisiones: índice con estado destacado, cuerpo por
secciones, tareas vinculadas, aceptar/rechazar/reabrir/sustituir y
recorrido de procedencia. Sin contrato nuevo ni tienda paralela:
todo viaja por `PUT /api/decisions/{id}` sobre el `DecisionStore`
existente (parches web `0115`–`0126`; el almacén ya admitía
`status` + `supersededBy` + `resolutionReason` y ya rechazaba los
ciclos de sustitución con 400 sin escribir).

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
- **Procedencia** en «Relaciones · N»: tareas enlazadas
  (`documentation`), sustituciones directas en ambos sentidos
  («Sustituida por …» sigue el puntero `supersededBy`; «Sustituye
  a …» se deriva del corpus visible y del archivo), origen
  registrado (pregunta promovida o movimiento entre proyectos,
  solo si el registro lo trae) y la razón de resolución vigente.
- **Panel de revisión** (sustituir): transición
  «Aceptada → Sustituida», selector de sustituta, aviso
  «Antes debes aceptar otra decisión.» sin candidatas y motivo
  obligatorio; el botón de confirmar queda deshabilitado sin
  candidatas. Cada confirmación se relee y se contrasta (estado,
  enlace y razón) antes de darla por buena; un rechazo real del
  servidor (p. ej. el ciclo) se muestra en el panel sin cierre ni
  aviso de éxito.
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
| adr 1440×900 | 0,97 % | — | 4,0 / 4 px | 0 | REQUIERE_REVISION |
| sustituir 1440×900 | 0,801 % | — | 0,0 / 4 px | 0 | REQUIERE_REVISION |
| adr 1280×720 | 1,427 % | +3 213 px | 4,0 / 4 px | 0 | DIFERENCIA |
| sustituir 1280×720 | 0,948 % | — | 0,0 / 4 px | 0 | REQUIERE_REVISION |
| adr 390×844 | 3,22 % | +7 309 px | 3 / 6 px | 0 | DIFERENCIA |
| sustituir 390×844 | 0,613 % | — | 2 / 6 px | 0 | REQUIERE_REVISION |

Sin controles ausentes salvo `relation_2` (la fila del documento
HOD-DOC-1 del prototipo; el modelo Rust no tiene relación
decisión→documento, ver excepciones) y sin recortados dentro de
la región (inventario por caso en el recibo).

## Recorridos reales (navegador contra el binario Rust)

Los nueve recorridos pasan y cada mutación se contrasta por tres
vías (respuesta PUT, `decision view` por CLI y relectura API) más
reapertura recargando la página; el diff de árbol prueba que solo
cambió el fichero decidido:

1. `indice_y_lectura`: índice con 4 decisiones (semilla + 3
   creadas por CLI en la copia), código `HOD-ADR-1`, estado
   «Aceptada», `Relaciones · 1`, selección por fila, búsqueda y
   filtro por estado con restauración.
2. `aceptar_con_motivo`: propuesta → Aceptada con motivo;
   CLI/API/reapertura contrastan estado y razón; el diff toca
   solo su fichero.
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
8. `movil_lectura`: a 390×844 sin desbordamiento horizontal.
9. `clasico_renderiza`: con el marco apagado se ve el registro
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
  sin acceso a la decisión recibe el mismo 403. La rama 404 del
  handler `put_decision` (denegación por registro tras pasar la
  puerta de ruta) queda declarada en las excepciones y no la
  ejercita este focal. No hay recorrido de navegador hosted.

## Excepciones propuestas (revisión independiente)

Verbatim en `exceptions` del recibo. En resumen: la fila
HOD-DOC-1 (dato: sin campo de relación a documentos en el modelo),
la fecha servida frente a «v1» (dato: sin contador de revisiones;
en móvil la fecha se oculta como la revisión en HDB-322 para no
alterar el salto de botones), las etiquetas de estado en español
(presentación; API/CLI conservan los valores configurados), el
cuerpo por secciones del modelo, el residuo numérico de
adr-1280 (1,427 %) y adr-390 (3,22 %) acotado por slices, el
editor por secciones frente al markdown libre del prototipo, la
procedencia sin diario por actor (solo razón vigente + cadena),
el título del panel fuera del alcance de bordes (glifo 1 frente a
4 de la semilla, dw=5 medido) y el alcance exacto del sin-permiso
hosted descrito arriba.

## NOT_RUN

- Lector de pantalla real (sin lector en el arnés); roles,
  `aria-label` y foco básico sí se ejercitan por DOM.
- Pintura del anillo de foco (el foco llega a los controles; su
  anillo no se aserta en píxeles).
- Navegador hosted gated (cubierto en el router por el focal
  citado, no por recorrido de navegador).
- Modo de un solo proyecto sin workspace (misma maqueta; la
  evidencia es sobre la copia workspace de laboratorio).
- Corrección independiente del cotejo (esta es la primera
  evidencia de R9-14).

## Riesgos

- El PUT de decisiones heredado no lleva cerca `expectedRevision`:
  el almacén serializa por registro y la UI contrasta por
  relectura, pero dos revisiones concurrentes válidas se aplican
  en orden sin 409 como en documentos.
- Con estados personalizados sin los estándar, la página envía la
  clave estándar si no hay equivalente configurado y el servidor
  la rechaza mostrando el error real en el panel.
- El enlace inverso se deriva del corpus visible y del archivo:
  una sustituta fuera del alcance autorizado simplemente no
  aparece.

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
