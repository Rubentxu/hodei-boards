# HDB-331 — Consola JSON de ejemplos declarativos y evidencia R9-19

La pestaña «Consola JSON» de Agentes deja de ser un marcador
reservado y pasa a ser la consola del prototipo construida sobre
el transporte y los contratos que ya existían, sin sandbox nuevo
y sin evaluar código en el cliente:

- **Editor, ejemplos y contrato.** El selector «Cargar ejemplo»
  lista las 52 operaciones del catálogo servido
  (`GET /api/capabilities/discover`); cada ejemplo se genera
  desde el contrato servido (campos obligatorios con los
  marcadores del SDK) y la tarjeta «Contrato real» describe la
  operación bajo el mismo contexto de perfil que la pestaña
  Catálogo (`GET /api/capabilities/describe`).
- **Validación y previsualización.** Ejecutar parsea el JSON y
  valida sin escribir: JSON inválido, operación desconocida,
  parámetros no admitidos y campos obligatorios ausentes o
  vacíos se rechazan con salida estructurada y código estable.
  Las lecturas y la previsualización (`task.view`, `task.next`
  sin reserva, `change.preview`) no piden confirmación ni
  mutan nada.
- **Confirmación y salida enlazada.** Toda escritura muestra
  primero la previsualización (`pending_confirmation`, sin
  petición alguna) y solo el botón «Confirmar ejecución» la
  aplica una vez, por la ruta local ya servida que usa el resto
  de Studio. La salida es JSON estructurado (`status`, `code`,
  `mutated`, `resultado`) y, cuando hay tarea, enlaza a ella
  («Abrir tarea»).
- **Perfil de lectura.** El perfil «Solo lectura» elegido en la
  pestaña Catálogo deniega las escrituras de la consola antes
  de emitir petición alguna, con el motivo y la alternativa.
- **Code Mode solo con ejecutor.** La consola consulta la nueva
  sonda de solo lectura `GET /api/code-mode/environment` (la
  misma puerta `check_environment` del ejecutor Podman fijado
  por digest que aplica el trabajador de equipo). Solo con el
  ejecutor verificado se expone el bloque «Code Mode ·
  ejecutor disponible»; si el entorno no verifica, la consola
  declara los motivos estables y no ofrece control alguno de
  Code Mode. Ninguna ruta ejecuta recetas en el navegador ni
  en el proceso local: sin ejecutor no hay sustituto.

## Qué existía ya y qué se construyó

Ya existía (HDB-241, HDB-228 y anteriores): el SDK declarativo
(`crates/hodei-boards/sdk/client.ts`, con `executeDeclarative`,
ejemplos puros desde el catálogo y validación con códigos),
el catálogo versionado de capacidades y sus rutas locales de
descubrimiento y descripción (HDB-327, con la pestaña Catálogo
ya entregada), las rutas locales de tareas,
coordinación y cambios que usa cada adaptador de la consola,
y el ejecutor Code Mode aislado con su sonda de entorno y su
trabajador (HDB-91/HDB-282/HDB-289). No se duplicó nada de eso
ni se añadió tienda paralela.

Se construyó (serie web 151–153, bundle `all_match: true`):

- `0151`: pestaña Consola JSON real en Agentes (editor,
  ejemplos, validación espejo del SDK, previsualización,
  confirmación única y salida enlazada), adaptadores de
  consola sobre las rutas locales existentes (las operaciones
  sin adaptador se rechazan declaradas, nunca sustituidas),
  puerta de perfil de lectura y bloque Code Mode condicionado
  a la sonda; ruta `GET /api/code-mode/environment` en la API
  local (sonda sin ejecutar receta alguna).
- `0152`: ajustes medidos en la primera captura (el editor
  calcula a 13px/21,45px como el prototipo medido, la salida
  lleva su margen superior de 12px, la ayuda declara la
  confirmación o revisión y las filas del contrato se recortan
  a una línea: el texto completo servido queda en Catálogo).
- `0153`: último ajuste medido (selector del ejemplo al peso
  400 del prototipo, titular del contrato a 14px y párrafo de
  Code Mode acortado).

## Reproducir

```bash
CARGO_TARGET_DIR=/ruta/a/target-dedicado CARGO_BUILD_JOBS=2 \
  cargo build --release -p hodei-boards -j2
python3 compat/runner/hdb331_receipt.py \
  --binary /ruta/a/target-dedicado/release/hodei-boards
python3 compat/runner/hdb331_receipt.py --verify compat/evidence/hdb-331/receipt.json
python3 compat/runner/hdb331_receipt.py --self-test
```

El bundle web se reconstruye desde el checkout del oráculo con
`scripts/rebuild_web_bundle.py --oracle <checkout> --write-assets
--out-manifest crates/hodei-boards/assets/web/manifest.json`
(serie de 153 parches, `all_match: true`). Los focales Rust se
corrieron con `-j2` y su salida íntegra quedó en esta carpeta:
`capability-traversal.txt` (s24, con el conteo a 153 parches),
`code-mode-environment.txt` (5 pruebas del entorno) y
`code-mode-document.txt` (la sonda de la ruta sin podman).
La relectura por SDK de los recorridos compila el SDK a un
bundle temporal con bun dentro del directorio de trabajo del
arnés y maneja `BoardsClient` real sobre su transporte CLI.

Nota de semilla: la semilla compartida archiva placeholders de
numeración (`R9-01 placeholder N`) que el prototipo no tiene;
el arnés los retira solo de la copia de laboratorio antes de
capturar (105 ficheros, declarado en
`seed.placeholder_alignment` del recibo), igual que en HDB-330.

## Veredictos (separados)

- **Integridad del arnés: PASS** — referencias del kit por SHA,
  semilla/CLI, determinismo run1/run2 (Δ 0,0 en los tres casos),
  recorridos ejecutados, negativos detectados y árbol de
  laboratorio acotado.
- **Veredicto de producto: FAIL (numérico, medido).** Los tres
  casos R9-19 incumplen el presupuesto de píxeles (>32 RGB) que
  fija AC5 aunque cumplen bordes y colores planos. La tabla
  cita la **corrida persistida (run2)** de este recibo: las PNG
  `console-*` guardadas aquí son la corrida 2 de la sesión
  original, y run1 mide idéntico en los tres (determinismo
  Δ 0,0 en el recibo). Las PNG de run1 de esa sesión **no** se
  conservaron (el directorio temporal de la corrida se retiró);
  en la corrección de HDB-331 el runner pasó a copiar también
  las de run1 y una re-corrida con el mismo binario reprodujo
  exactamente los seis porcentajes y conteos declarados
  (2,158/2,109/3,280 %): esas PNG de run1 quedan aquí como
  `console-*-run1.png`. El Δ 0,0 de la sesión original sigue
  descansando en el recibo (`visual.determinism` de
  `receipt.json`), ahora corroborado por la re-corrida; no se
  afirma que las PNG `*-run1.png` sean las de aquella sesión.

| Estado | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| consola | 2,158 % (23426 px) DIFERENCIA | 2,109 % (15882 px) DIFERENCIA | 3,280 % (10797 px) DIFERENCIA |

El presupuesto del 1 % sería 10854 px a 1440×900, 7531 px a
1280×720 y 3291 px a 390×844: el exceso medido es 12572, 8351
y 7506 px respectivamente. Ninguna excepción convierte este
FAIL en PASS: se descompone abajo y se declara tal cual, sin
recomputar a otro veredicto.

Bordes máximos: 1,0 px en los tres casos (tolerancia 4/6;
alcance `CONSOLE_EDGE_KEYS`). El borde inferior de la tarjeta
de contrato queda fuera de ese inventario por la causa
declarada en Excepciones: el «bordes en tolerancia» aplica
solo a los bordes inventariados, no a ese; si entrara, su
delta horizontal equivalente sería 124,9 px a escritorio y
200,9 px en móvil, no 1,0 px. Planos: 0 en los tres. Slices con suma y resto
que cuadran en los tres casos (identidad del arnés). El suelo
del rasterizador (prototipo local frente a referencia del kit)
mide 0,098 % a 1440, 0,144 % a 1280 y 0,323 % a 390: el grueso
del exceso no es suelo de rasterización.

Atribución del exceso (slices de run1, con máscara y en crudo en
el recibo; run1 y run2 miden idéntico):

- **Slice contrato: 7281 px a 1440, 7072 px a 1280 y 2061 px a
  390** (en 390 solo la parte visible de la tarjeta entra en la
  ventana). Dentro de la tarjeta, las filas con valor idéntico
  al prototipo miden cero; el coste vive en (a) la fila
  Resultado recortada a una línea —el texto servido completo
  («The selected task with its selection keys; with --claim,
  the reservation and its context capsule.») frente al resumen
  del prototipo («Candidato o reserva»)—, (b) la fila API
  («GET /api/work/next» servido frente a «Sin mapear» del
  prototipo) y (c) las cuatro filas finales del prototipo
  (Requisitos, Prueba negativa, Recuperación y Verificación),
  que **no tienen fuente servida** y se omiten en lugar de
  rellenarlas con los textos de demostración: sus glifos son
  el grueso del slice a escritorio. Rust conserva la autoridad
  del texto servido; la pestaña Catálogo muestra el contrato
  completo sin recorte.
- **Resto: 13575 px a 1440, 6234 px a 1280 y 6172 px a 390**,
  fuera de todo rect elemental medido. Es inferencia causal
  sobre las bandas del recibo (cabecera/editor_contrato/resto):
  a 1440 la banda bajo las tarjetas suma 7445 px y es el bloque
  Code Mode nuevo (título, línea de entorno con el digest y
  párrafo de límites), territorio que la referencia no tiene;
  a 1280 y 390 el resto lo dominan los glifos del párrafo de
  ayuda honesto («contra la API local de Rust», tres líneas a
  1280/390) frente al «sin conexión con Rust» del prototipo,
  más el alcance «Coordinación local · Ilargia» servido frente
  a «Simulación local · Ilargia» y el residuo del topbar
  compartido (banda cabecera: 497 px en los tres tamaños).
- **Editor y salida:** ejemplo 255 px, editor 504/527/499 px,
  botones 907 px y salida 904/887/903 px. El editor ya respira
  a 13px/21,45px medidos y la caja de salida lleva su margen de
  12px; la palabra distinta del marcador («ejecución» frente a
  «simulación») y la ayuda honesta explican el resto. Título y
  titular del contrato miden 0–1 px de borde.

## Recorridos reales (navegador contra el binario Rust)

Actor Ilargia sobre la copia de laboratorio del workspace,
servidor `browser` propio del arnés. Cada escritura se contrasta
antes/después desde el frontmatter en disco (oráculo
independiente de la API):

1. **Crear desde agente y abrir en GUI** — la CLI crea
   «Tarea agente HDB-331» (HOD-116) en la copia; el tablero la
   muestra en pantalla.
2. **Consola: crear con confirmación** — `task.create` por la
   consola deja primero `pending_confirmation` con el árbol
   HOD byte a byte intacto (instantáneas SHA antes/después);
   «Confirmar ejecución» crea HOD-117 una sola vez y muestra
   la salida enlazada («Abrir tarea» abre su ficha en la GUI).
3. **Editar en GUI y releer por SDK y CLI** — `task.edit` por
   la consola (también pendiente→confirmada) renombra HOD-117;
   el título se relee idéntico desde el disco, desde
   `task view --json` por CLI y desde `BoardsClient` del SDK
   (`executeDeclarative` sobre su transporte CLI, perfil de
   lectura).
4. **Lecturas sin confirmación** — `task.view` (HOD-101:
   «Validar el destino de cada propuesta») y `task.next`
   (candidato HOD-101) se ejecutan sin botón de confirmación y
   sin escribir nada (árbol intacto).
5. **JSON inválido no escribe** — `{oops` responde
   `INVALID_JSON` con `mutated: false` y el árbol intacto.
6. **Validación sin escritura** — faltan campos
   (`INVALID_INPUT`, `missingFields: [title]`), operación
   desconocida (`UNKNOWN_CAPABILITY`) y parámetro no admitido
   (`UNADMITTED_PARAMETER`): ninguno escribe.
7. **Perfil de lectura no escribe** — con «Local · Solo
   lectura» en Catálogo, `task.create` por la consola responde
   `READ_ONLY_PROFILE` sin emitir petición (sin botón de
   confirmación) y el árbol queda intacto.
8. **Code Mode solo con ejecutor** — `GET
   /api/code-mode/environment` responde `ready: true` con
   podman 6.2.1; el ping real al trabajador
   `code-mode-worker` confirma `ready: true`; la consola
   expone el bloque con el digest fijado
   (`sha256:d348…`) y ningún control de ejecución de recetas.
9. **Runtime ausente sin sustituto** — el servidor se reinicia
   con un `PATH` vacío: la sonda responde `ready: false` con
   `podman_missing`, la consola declara «Code Mode no
   expuesto» sin bloque, el JSON inválido sigue rechazado y
   `task.view` sigue funcionando por la API local, todo sin
   escribir nada.

## Negativos ejecutados

API: `describe` de una operación desconocida (404 ausente),
`describe` de escritura bajo perfil de lectura (403 denegado),
crear tarea sin título (400, sin escritura) y la forma de la
sonda de entorno (200 con `ready` booleano). El diff de árbol
de los recorridos prueba que solo cambió la copia HOD (2 rutas
nuevas: las tareas de los recorridos 1 y 2, ya renombrada la
segunda); las copias PK y ND quedaron byte a byte idénticas.
Los focales Rust persistidos cubren además el manifiesto del
bundle a 153 parches con `all_match` (`capability-traversal.txt`),
la sonda de entorno con su puerta cerrada sin podman
(`code-mode-environment.txt`) y el documento de la ruta sin
runtime (`code-mode-document.txt`).

## Excepciones (resumen; texto completo en `receipt.json`)

- **Región:** la consola usa el recorte de contenido
  x=[234,W) escritorio / x=[0,W) móvil, y=[0,H) (el rail R9-02
  queda fuera por construcción, como en HDB-327/330).
- **Contrato:** once filas servidas con Resultado a una línea
  (texto completo en Catálogo) y las cuatro filas finales del
  prototipo omitidas por carecer de fuente servida — sus
  glifos se miden en el slice contrato y son la causa principal
  declarada del FAIL numérico a escritorio. Las filas servidas
  son más largas que los resúmenes del prototipo, pero la
  tarjeta neta es más corta (−124,94 px a escritorio y
  −200,88 px en móvil en el borde inferior medido por
  landmarks) porque faltan esas cuatro filas finales: filas
  servidas más largas, tarjeta neta más corta. Por eso el
  borde inferior queda fuera de `CONSOLE_EDGE_KEYS`.
- **Textos honestos:** la ayuda y el marcador de salida dicen
  el transporte real (API local, confirmación o revisión,
  «Resultado de la ejecución») frente al «sin conexión» y la
  «simulación» de la demostración. No se copian los textos de
  demostración ni para el contrato ni para la ayuda.
- **Bloque Code Mode:** territorio nuevo bajo las tarjetas,
  presente solo con el ejecutor verificado; su coste se mide
  en la banda resto y en los recorridos 8–9. Sin ejecutor, la
  declaración de ausencia ocupa su lugar sin controles.

## NOT_RUN

- Lector de pantalla real y pintura del anillo de foco en
  píxeles (roles, foco y teclado ejercitados por DOM).
- Navegador real de usuario fuera de Chromium (los recorridos
  corren en el Chromium headless del arnés; no se afirma
  Safari, Firefox ni el navegador instalado de la persona).
- Ejecución de recetas Code Mode desde la consola: el servidor
  local no compone el servicio hospedado ni el trabajador de
  equipo; la disponibilidad se prueba con la sonda real y el
  ping del trabajador, sin ejecutar ninguna receta ni
  sustituirla en el proceso local.
- Recorridos en perfil hospedado (la consola es del perfil
  local; con `HODEI_BOARDS_HOSTED_MODE=1` el binario local ni
  arranca y no hay cobertura hospedada ejecutable sobre él).
- Corrección independiente (primera evidencia de R9-19).

## Riesgos

- La validación admite los campos declarados por el contrato
  servido (properties y condicionales) y, solo para
  `task.next`, el campo `claim` que la semántica del SDK ya
  admite (preview por defecto; reserva solo con `claim` y
  confirmación, una sola aplicación).
- Las operaciones sin adaptador de consola (escrituras de
  documentos y decisiones, preguntas, evidencias de escritura,
  sync y similares) se rechazan con `UNSUPPORTED_OPERATION`:
  el selector las ejemplifica y describe, pero ejecutarlas
  aquí sería inventar una ruta; siguen disponibles por CLI y
  SDK.
- El actor de las acciones es el actor local autodeclarado del
  perfil local, el mismo de la ficha y de las demás páginas
  Studio; el perfil de solo lectura se elige en la pestaña
  Catálogo y la consola lo aplica antes de emitir petición
  (el rechazo lo declara con la alternativa).
- La tarjeta de contrato servido es más corta que la del
  prototipo (once filas, sin las cuatro finales): a 720 y en
  móvil el resto de la tarjeta continúa bajo el pliegue y se
  consulta con desplazamiento de página; ningún control queda
  recortado en el DOM (inventario medido por caso en el recibo).
