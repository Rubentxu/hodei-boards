# HDB-333 — Completar los diez recorridos de Studio con datos aislados (R9-26)

La ruta «Recorridos» deja de ser la vista declarada y pasa a ser la
página del prototipo servida por Rust, conectada al catálogo de
recorridos guiados que ya existía, sin ejecutar mutación alguna
desde la guía:

- **Rejilla de diez tarjetas con acción Empezar.**
  Número, título, descripción y botón Empezar conservan los textos
  del prototipo (referencia visual R9-26). Empezar solo navega al
  destino real de cada tarjeta (Tareas en alcance completo,
  Preguntas, Documentos, Agentes, la consola de Agentes en la
  tarjeta 05, Revisiones, Planificación, Sincronización,
  Ejecuciones y Archivo) y abre la barra contextual; ningún paso
  se ejecuta solo.
- **Guía contextual con separación ejemplo/real.**
  La barra sigue al usuario por el destino con la insignia
  «Ejemplo aislado · example-hod», el título del recorrido y, por
  paso, capacidad real del catálogo, actor (`example-guide` o
  `example-agent`), proyecto ejemplo y efectos declarados
  (solo lectura o escritura). Tu actividad real en el destino
  nunca se presenta como ejemplo ni al revés.
- **Cierre con retorno de foco y denegación explicada.**
  Cerrar la guía (botón o Escape) devuelve el foco al botón
  Empezar que la abrió. Si el perfil no puede escribir, la barra
  declara la denegación con los pasos afectados y nombra la
  alternativa de solo lectura, espejando la resolución Rust de
  `guided_tours::resolve_capability_access` (denegado ≠ ausente).

## Qué existía ya y qué se construyó

Ya existía: el catálogo completo en
[`guided_tours.rs`](../../../crates/hodei-boards/src/guided_tours.rs)
(HDB-240: diez recorridos cuyos pasos apuntan a capacidades reales
del catálogo versionado, guía compartida por CLI/MCP, resolución
de acceso con alternativa y espacio de ejemplos aislado con
apertura perezosa, rechazo de solapes y reset/exit que preservan
el proyecto activo), sus focales
(`tests/guided_tours.rs`: mismo catálogo en CLI y MCP, de pregunta
a decisión y de agente a recibo sobre capacidades reales,
aislamiento del espacio de ejemplos y denegación con
alternativa), las cadenas de destino ya entregadas (conversación
y decisiones HDB-319/HDB-326, tomas HDB-328, centro de ejecuciones
HDB-329 con su FAIL visual honesto en 1280/390, continuidad
HDB-316 y recetas HDB-332) y la ruta `guide` como vista declarada
del marco Studio (HDB-309). No se duplicó nada de eso ni se
inventó un catálogo paralelo: las tarjetas 01–09 mapean uno a uno
a los recorridos 01–09 del catálogo Rust.

Se construyó (serie web 156–158, bundle `all_match: true`,
conteo de `capability_traversal` a 158 en el mismo commit):

- `0156`: página Recorridos de Studio (rejilla, navegación a
  destinos reales, barra contextual con insignia de ejemplo,
  actor/proyecto/efectos por paso, denegación con alternativa y
  retorno de foco al cerrar); la entrada del pie deja de ser
  declarada.
- `0157`: ajuste medido en la evidencia (la rejilla adopta el
  ritmo medido en el prototipo: hueco título-intro de 20 px en
  escritorio y 12 px en móvil, márgenes 6/12 px de la descripción
  de cada tarjeta e interlineados a 1,48, con el botón Empezar
  tras la descripción en lugar de fijado al pie).
- `0158`: último ajuste medido (el título de cada tarjeta adopta
  el interletraje de −0,4 px medido en el prototipo).

La tarjeta 10 sigue el destino del prototipo («Recuperar
elementos» → Archivo), mientras el recorrido 10 del catálogo
Rust (`discover-and-safeguard` → `instructions.get`) conserva su
acreditación por el focal de denegación y por la alternativa de
solo lectura; esa divergencia declarada no se oculta ni se
convierte en un catálogo paralelo en la página.

## Reproducir

```bash
CARGO_TARGET_DIR=/ruta/a/target-dedicado CARGO_BUILD_JOBS=2 \
  python3 scripts/build_once.py --repo . \
  --target x86_64-unknown-linux-gnu --receipt /ruta/build-once-receipt.json
HDB333_BUILD_ONCE=/ruta/build-once-receipt.json \
  python3 compat/runner/hdb333_receipt.py --binary /ruta/a/hodei-boards
python3 compat/runner/hdb333_receipt.py --verify compat/evidence/hdb-333/receipt.json
python3 compat/runner/hdb333_receipt.py --self-test
```

El bundle web se reconstruye desde el checkout del oráculo con
`scripts/rebuild_web_bundle.py --oracle <checkout> --write-assets
--out-manifest crates/hodei-boards/assets/web/manifest.json`
(serie de 158 parches, `all_match: true`). Los focales Rust se
corrieron con `-j2` y su salida íntegra quedó en esta carpeta:
`capability-traversal.txt` (s24, con el conteo a 158 parches) y
`guided-tours.txt` (4 pruebas: catálogo CLI/MCP, pregunta-decisión
y agente-recibo sobre capacidades reales, aislamiento del espacio
de ejemplos y denegación con alternativa).

**Trazabilidad del binario.** El recibo (`binario`) cita el
build-once real de esta evidencia: revisión
`d257a04a66dc0e11a18b61220b209b9bec55dc79` (línea de versión
`d257a04a66dc`, sha256 del artefacto
`b1505282a6f44f4b6d7bc7fbd744e556db55722cd1bfa1338e636bfbaecb67a4`,
recibo build-once sha256
`ce0d7a5e6240f3ab06ec655ea3cbd4c58029cae75df8391389a08a828407c57a`
con `artifact_matches: true`). El fichero se persiste junto a
esta evidencia en
[`build-once-receipt.json`](build-once-receipt.json) (mismo
sha256 citado; su `artifact.sha256` coincide con el
`binario.sha256` del recibo). Las correcciones posteriores a
`d257a04a` solo ajustan el arnés y esta carpeta, sin tocar
producto ni bundle: el binario probado sigue siendo el de esa
revisión, igual que en HDB-332.

Notas de semilla: la semilla compartida archiva placeholders de
numeración (`R9-01 placeholder N`) que el prototipo no tiene; el
arnés los retira y restaura las dos dependencias entre proyectos
(HOD-101 → ND-101 y HOD-102 → PK-101) solo en la copia de
laboratorio antes de capturar (declarado en
`seed.placeholder_alignment` y `seed.dependency_alignment` del
recibo), igual que en HDB-330/331/332. La guía no siembra nada:
los recorridos navegan sobre esa copia y las cadenas explícitas
escriben solo fichas de laboratorio atribuidas por etapa.

## Veredictos (separados)

- **Integridad del arnés: PASS** — referencias del kit por SHA,
  semilla/CLI, determinismo run1/run2 (Δ 0,0 en los tres casos),
  recorridos ejecutados, negativos detectados y árbol de
  laboratorio acotado a los ficheros de registro.
- **Veredicto de producto: PASS.** Los tres casos R9-26 cumplen
  el presupuesto de píxeles (>32 RGB), bordes y colores planos.
  La tabla cita la **corrida persistida (run2)** de este recibo:
  las PNG `guide-*` guardadas aquí son la corrida 2, y run1 mide
  idéntico en los tres (determinismo Δ 0,0 en el recibo); las PNG
  de run1 quedan también aquí como `*-run1.png` (ambas corridas
  persistidas).

| Estado | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| guide | 0,074 % (804 px) | 0,107 % (804 px) | 0,045 % (148 px) |

El presupuesto del 1 % sería 10854 px a 1440×900, 7531 px a
1280×720 y 3291 px a 390×844: ningún caso lo supera. Bordes
máximos: 0,0 px en los tres tamaños (tolerancia 4/6; alcance
`GUIDE_EDGE_KEYS`). Planos: 0 en los tres casos. Sin controles
ausentes en el inventario DOM de ningún caso; a 390×844 la
tercera tarjeta y su botón quedan bajo el pliegue (contenido
desplazable, igual que en el prototipo medido: su botón nace en
y=871). Slices que cuadran con suma y resto en los tres casos
(identidad del arnés).

Atribución (slices de la corrida persistida; run1 y run2 miden
idéntico):

- **Elementos medidos:** título, intro, botón 01 y tarjetas 01–03
  a 0 px en los tres tamaños (el interletraje −0,4 px medido en
  el prototipo alineó el glifo de cada título de tarjeta, que
  antes desplazaba ~1300 px por tarjeta y dejaba los tres casos
  en 1,036–1,241 %).
- **Resto:** 804 px a escritorio (y 24–36) y 148 px en móvil
  (y 23–75), íntegros en la franja del rótulo compartido del
  topbar (servido frente al del prototipo); las bandas de intro,
  tarjetas y resto miden 0 px fuera de los rects elementales.

## Recorridos reales (teclado en el arnés, cadenas con Rust)

Actor Ilargia sobre la copia de laboratorio del workspace,
servidor `browser` propio del arnés. Cada escritura se contrasta
antes/después desde los ficheros de registro en disco
(`backlog/**/*.md`):

1. **Las diez tarjetas por teclado** — Tab hasta el botón Empezar
   de cada tarjeta (27–36 pulsaciones desde el inicio de la
   página, sin ninguna inalcanzable), Enter, destino real y
   encabezado registrados, y retorno de foco al mismo botón tras
   cerrar la guía también por teclado. La navegación pura dejó
   los registros byte a byte intactos en las diez (0 escrituras):

   | # | Tarjeta | Destino | Encabezado |
   | --- | --- | --- | --- |
   | 01 | Coordinar tres proyectos | `/board` | Hodei Boards |
   | 02 | Responder y documentar | `/board?needsFeedback=true` | Preguntas |
   | 03 | Crear un manual de equipo | `/documentation` | Documentos |
   | 04 | Delegar trabajo | `/agents` | Agentes |
   | 05 | Probar una herramienta | `/agents` | Agentes |
   | 06 | Resolver un conflicto | `/review` | Revisiones |
   | 07 | Planificar una entrega | `/milestones` | Planificación |
   | 08 | Recuperar tras desconexión | `/sync` | Sincronización |
   | 09 | Seguir una ejecución | `/execution` | Ejecuciones |
   | 10 | Recuperar elementos | `/archived` | Archivo |

   En la tarjeta 05 el arnés abre realmente la pestaña de
   consola de Agentes (`studio-agents-tab-console`) y comprueba
   ahí el editor JSON (`studio-console-input`, un `textarea`
   dentro de `studio-console-editor`) y la presencia de
   `task.create` en el área de consola excluyendo el texto de
   la barra contextual (campos `console_tab_opened`,
   `console_editor_present` y
   `console_task_create_excluding_bar` —más
   `console_area_mentions_task_create`— de
   `journeys.keyboard-test-a-tool` en el recibo), sin ejecutar
   nada: el snapshot de registros que prueba las cero
   escrituras se toma tras abrir la pestaña. En la 09 se
   registran destino, encabezado y controles reales del centro de
   ejecuciones conservando su FAIL visual de HDB-329 en
   1280/390, sin repintarlo a PASS.
2. **De pregunta a decisión con Rust** — sobre la ficha de
   laboratorio HOD-116: `task ask` escribe la pregunta,
   `task promote-answer` sin responder se niega (exit 1) sin
   escribir nada, `task answer` registra la respuesta y
   `task promote-answer` crea en disco
   `backlog/decisions/decision-2 - ¿Qué-debe-cubrir-el-recorrido-guiado.md`.
   Cada pieza se escribe una sola vez: el riesgo de HDB-319
   (guardado secuencial sin clave de idempotencia; una respuesta
   perdida podría duplicar pregunta o comentario al reintentar)
   queda declarado en la entrada del recibo, no oculto.
3. **De agente a recibo con Rust** — sobre HOD-101 (la ficha de
   laboratorio con criterios; HOD-117 se crea como reserva y
   queda intacta en lo atribuido): `task claim` como
   `example-agent`, `task evidence add` con resultado declarado
   (ev-f7735721…), `task evidence accept` con `--accept-by
   Ilargia` (ev-cc0d51db…), listado de evidencias, y ejecución
   `exec-b052a49a1ccfb7a06f6c9c42`: `request` + `deliver` +
   `state` con recibos
   `exec-b052a49a1ccfb7a06f6c9c42:receipt:1` y
   `exec-b052a49a1ccfb7a06f6c9c42:receipt:2` persistidos como
   campos propios (`execution_receipt_ids`,
   `execution_receipt_ids_deliver` y
   `execution_receipt_ids_state` de `journeys.agente-a-recibo`,
   con `execution_result_pass_deliver/state` en `true`) y
   resultado `pass` releído.
   Aceptar el criterio 99 se niega sin cambiar el listado.
4. **Denegación y ausencia con Rust** — `capabilities describe`
   con permiso de lectura: `task.promote-answer` queda `denied`
   (`permission-denied`, nunca disfrazada de ausente), una
   capacidad desconocida queda `absent` y `task.view` sigue
   `available` como alternativa de solo lectura
   (`negatives_api` del recibo). El focal `guided-tours.txt`
   persiste además la resolución con alternativa de
   `resolve_capability_access` y el aislamiento del espacio de
   ejemplos (solapes rechazados, reset/exit sin tocar el proyecto
   activo).

El diff final de registros prueba que solo cambiaron las fichas
de laboratorio de los recorridos (HOD-116, HOD-117 por su
creación y la decisión-2 promovida); HOD-101 no cambió de cuerpo
porque su evidencia y ejecución son estado del servidor, no
escritura de registro, y así se declara. Las copias PK y ND del
laboratorio quedaron byte a byte idénticas, y el árbol del
usuario se verificó por SHA antes/después
(`seguridad_regresion.isolation.ok: true`): ninguna semilla ni
ningún recorrido contamina datos del usuario.

## Negativos ejecutados

Teclado: cero escrituras tras navegar con las diez tarjetas;
promoción sin respuesta denegada sin escribir (cadena 2);
aceptación de evidencia de criterio desconocido denegada sin
cambiar el listado (cadena 3). Catálogo: denegado≠ausente y
alternativa disponible por `capabilities describe`
(`negatives_api`). Focales Rust persistidos: solape del espacio
de ejemplos rechazado, denegación con alternativa y manifiesto
del bundle a 158 parches con `all_match`
(`capability-traversal.txt`, `guided-tours.txt`).

## Excepciones (resumen; texto completo en `receipt.json`)

- **Región:** la vista usa el recorte de contenido
  x=[234,W) escritorio / x=[0,W) móvil, y=[0,H) (el rail R9-02
  queda fuera por construcción, como en HDB-327/330/331/332).
- **Alineación de semilla:** placeholders retirados y
  dependencias entre proyectos restauradas solo en la copia de
  laboratorio (declarado arriba), igual que en las evidencias
  hermanas.
- **Destino 09:** el centro de ejecuciones conserva el FAIL
  visual de HDB-329 en 1280/390; el recorrido registra su
  destino y efecto reales y no lo convierte en PASS.
- **Tarjeta 10:** sigue el destino del prototipo (Archivo); el
  recorrido 10 del catálogo Rust se acredita por el focal y por
  `instructions.get`, sin catálogo paralelo en la página.

## NOT_RUN

- Lector de pantalla real y pintura del anillo de foco en
  píxeles (roles, foco y teclado ejercitados por DOM; el
  teclado es el del Chromium headless del arnés, no un teclado
  físico de la persona).
- Navegador real de usuario fuera de Chromium (no se afirma
  Safari, Firefox ni el navegador instalado).
- Denegación en la GUI bajo perfil sin escritura (snapshot
  hospedado): el servidor local del arnés es escribible y con
  `HODEI_BOARDS_HOSTED_MODE=1` el binario local ni arranca; la
  resolución denegada/con su alternativa se acredita con Rust
  (`capabilities describe` y el focal persistido), nunca con un
  PASS fingido en la barra.
- Recorridos en perfil hospedado (sin cobertura hospedada
  ejecutable sobre el binario local).
- Corrección independiente (primera evidencia de R9-26).

## Riesgos

- La guía nunca ejecuta pasos: Empezar solo navega y abre la
  barra contextual; toda escritura exige la acción explícita de
  la persona en el destino, sobre sus datos reales. Los ejemplos
  se apoyan en el espacio aislado de HDB-240 (actor, proyecto y
  efectos declarados en la barra), cuyo focal prueba que
  reset/exit preservan el proyecto activo.
- El guardado secuencial por pieza de HDB-319 sin clave de
  idempotencia puede duplicar pregunta o comentario si una
  respuesta se pierde tras escribir; la cadena de esta evidencia
  escribe cada pieza una sola vez y lo declara.
- El centro de ejecuciones (destino de la tarjeta 09) conserva
  el FAIL visual honesto de HDB-329 en 1280×720 y 390×844; la
  cadena agente-a-recibo se valida por la CLI de Rust.
- La barra vive en `sessionStorage` de la pestaña: cerrar la
  pestaña descarta el contexto sin tocar dato alguno y el foco
  solo se devuelve al cerrar con la barra activa.
