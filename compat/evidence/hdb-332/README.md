# HDB-332 — Previsualizar recetas y retomar relevos (R9-21)

La ruta «Recetas y relevos» deja de ser la vista declarada y
pasa a ser la página del prototipo servida por Rust sobre los
contratos que ya existían, sin motor de recetas nuevo, sin
tienda paralela y sin ejecutar código en el cliente:

- **Recetas con selección, límites y vista previa por destino.**
  El formulario (Operación, Ámbito, Previsualizar) conserva los
  textos del prototipo porque son ciertos también sobre el
  transporte servido. Previsualizar calcula las candidatas en
  local sobre el corpus servido (proyecto activo o todos los
  proyectos en el ámbito completo) sin escribir nada, con las
  reglas del propio prototipo sobre campos servidos: dependencia
  no resuelta o ausente en el ámbito, reserva activa de otro
  actor y pregunta sin respuesta bloquean los modos 0 y 1; el
  modo 2 (dependencias externas) es solo diagnóstico. Cada fila
  se puede deseleccionar; la línea de destinos declara los
  proyectos destino y el límite de operaciones (50, el
  presupuesto del SDK). «Preparar propuestas» pide primero una
  confirmación explícita (cancelarla no emite petición alguna)
  y acuña una previsualización real por proyecto destino solo
  con lo seleccionado, todavía sin tocar ninguna tarea;
  «Aplicar seleccionadas» aplica esos tokens una sola vez y
  corrobora cada recibo contra el persistido en la revisión,
  como la bandeja de Revisiones (HDB-328).
- **Relevos con cápsula a otro actor.** La sección lista las
  propuestas pendientes o en conflicto de otro actor; abrir una
  muestra su revisión y la cápsula de contexto de su primera
  tarea (descargable), y «Tomar relevo y aplicar» la toma en
  revisión —la toma local re-enlaza el token conservando al
  proponente original en el sidecar (HDB-328), sin redefinir
  ese contrato: la hospedada sigue intransferible— y la aplica
  con el mismo cotejo de recibos. Sin relevos se muestra el
  vacío honesto del prototipo.
- **Descarga de la simulación.** Como en el prototipo, la
  simulación se descarga como JSON con la operación, el ámbito,
  el límite y cada ítem con su revisión esperada, su estado
  propuesto y si quedó seleccionado.

## Qué existía ya y qué se construyó

Ya existía: el motor de recetas por lotes del SDK
(`crates/hodei-boards/sdk/recipe.ts`, HDB-102 y HDB-260:
`simulateBatchRecipe` con límites, cancelación y ejecutor
aislado obligatorio, `applyBatchRecipePlan` con confirmación
solo de lo seleccionado y presupuesto previo a cualquier
escritura, `reconcileBatchRecipe`), la continuidad entre
actores (HDB-259: cápsulas de contexto, reservas y entregas),
los relevos de Agentes (HDB-324, con su suelo del kit en la
vista `agents` ya declarado: no existe operación de
transferencia de reserva) y la toma local de propuestas con
procedencia preservada (HDB-328), más la ruta compartida de
previsualización/aplicación de cambios que usan la ficha, las
Revisiones y la consola JSON. No se duplicó nada de eso.

Se construyó (serie web 154–155, bundle `all_match: true`,
conteo de `capability_traversal` a 155 en el mismo commit):

- `0154`: página Recetas y relevos de Studio (formulario,
  resultado con selección/límites/descarga, confirmación de
  preparación, tokens por destino con aplicación única y
  recibos corroborados, relevos con cápsula y toma) sobre
  `previewTaskChange`/`applyTaskChange`/`takeChangeReview`
  existentes; la entrada del rail deja de ser declarada.
- `0155`: ajuste medido en la evidencia (la descarga usa el
  documento global sin sombrear el parámetro, que rompía el
  clic, y el formulario adopta el ritmo medido en el prototipo:
  separación de 12 px con los márgenes 6/12 px del párrafo
  introductorio y titulares a 1,48).

## Reproducir

```bash
CARGO_TARGET_DIR=/ruta/a/target-dedicado CARGO_BUILD_JOBS=2 \
  cargo build --release -p hodei-boards -j2
python3 compat/runner/hdb332_receipt.py \
  --binary /ruta/a/target-dedicado/release/hodei-boards
python3 compat/runner/hdb332_receipt.py --verify compat/evidence/hdb-332/receipt.json
python3 compat/runner/hdb332_receipt.py --self-test
```

El bundle web se reconstruye desde el checkout del oráculo con
`scripts/rebuild_web_bundle.py --oracle <checkout> --write-assets
--out-manifest crates/hodei-boards/assets/web/manifest.json`
(serie de 155 parches, `all_match: true`). El focal Rust se
corrió con `-j2` y su salida íntegra quedó en esta carpeta:
`capability-traversal.txt` (s24, con el conteo a 155 parches).
La relectura por SDK de los recorridos compila el SDK a un
bundle temporal con bun dentro del directorio de trabajo del
arnés y maneja `BoardsClient` real sobre su transporte CLI; el
enlace de receta del SDK se hace por el directorio `backlog`
canónico, que es el ámbito que acuña el servidor
(`local_binding`).

**Trazabilidad del binario.** El recibo (`binario`) cita la
revisión `94837f58` del binario (línea de versión
`94837f58f553`, sha256
`62ca832d03fafc91d2abd026ae59a7b88fecd17f00f63c2a69c354027b0ee447`)
con `build_once_receipt: NOT_FOUND`; la revisión independiente
verificó el SHA del binario y la equivalencia de código
(`94837f58` = código; `66104e0` solo añade esta evidencia), y el
build-once se registrará en las evidencias futuras. No se fabrica
un build-once retroactivo ni se regenera el recibo con datos
inventados.

Notas de semilla: la semilla compartida archiva placeholders de
numeración (`R9-01 placeholder N`) que el prototipo no tiene y
pierde las dependencias entre proyectos de `semilla.json` al
recrearla por CLI (HOD-101 y HOD-102 llegan sin dependencias);
el arnés retira los placeholders y restaura esas dos
dependencias solo en la copia de laboratorio antes de capturar
(declarado en `seed.placeholder_alignment` y
`seed.dependency_alignment` del recibo; HOD-101 → ND-101 y
HOD-102 → PK-101, los mismos títulos del prototipo), igual que
en HDB-330/HDB-331. Sin esa alineación declarada, la vista
simular ofrecería 2 candidatas en la captura pristine porque
el corpus servido, sin las dependencias del prototipo, tiene
HOD-101 y HOD-102 libres; con las dependencias restauradas el
corpus de laboratorio es el del prototipo y la simulación
pristine mide 0 candidatas en ambas superficies. Alcance de esa
alineación: las dependencias entre proyectos del corpus alineado
(HOD-101 → ND-101 y HOD-102 → PK-101, restauradas en la copia de
laboratorio) se alcanzan editando el `.md` (store del producto,
respetado por lo servido) y no por `task create --depends-on`
dentro de un proyecto local único, que lo rechaza con exit 1
(«dependencies do not exist … local working copy», observado por
la revisión independiente). Esta evidencia cubre la lectura y el
gating servido sobre ese corpus alineado, no la creación por CLI
de dependencias entre proyectos, y no se afirma lo contrario.

## Veredictos (separados)

- **Integridad del arnés: PASS** — referencias del kit por SHA,
  semilla/CLI, determinismo run1/run2 (Δ 0,0 en los seis casos),
  recorridos ejecutados, negativos detectados y árbol de
  laboratorio acotado a los ficheros de registro.
- **Veredicto de producto: PASS.** Los seis casos R9-21
  cumplen el presupuesto de píxeles (>32 RGB), bordes y colores
  planos. La tabla cita la **corrida persistida (run2)** de
  este recibo: las PNG `recipes-*`/`simular-*` guardadas aquí
  son la corrida 2, y run1 mide idéntico en los seis
  (determinismo Δ 0,0 en el recibo); las PNG de run1 quedan
  también aquí como `*-run1.png` (ambas corridas persistidas,
  lección de HDB-330/331).

| Estado | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| recipes | 0,112 % (1220 px) | 0,209 % (1571 px) | 0,914 % (3008 px) |
| simular | 0,327 % (3550 px) | 0,732 % (5516 px) | 0,726 % (2391 px) |

El presupuesto del 1 % sería 10854 px a 1440×900, 7531 px a
1280×720 y 3291 px a 390×844: ningún caso lo supera. Bordes
máximos: 0,42 px a escritorio y 0,42–0,84 px en móvil
(tolerancia 4/6; alcance `RECIPES_EDGE_KEYS`). Planos: 0 en los
seis casos. Sin controles ausentes en el inventario DOM de
ningún caso. Slices que cuadran con suma y resto en los seis
casos (identidad del arnés).

Atribución (slices de la corrida persistida; run1 y run2
miden idéntico):

- **Formulario:** título 0 px en los seis casos; operación y
  ámbito 0 px; botón 91–97 px (el glifo del icono y el texto
  centrados sobre el fondo plano). El ritmo medido del
  prototipo (separación 12 px, márgenes 6/12 px del introductorio,
  titulares a 1,48) deja selects, botón y cajas a ≤0,42 px de
  borde a escritorio.
- **Resultado:** recipes 0 px en los tres tamaños (caja vacía
  idéntica); simular 639 px a 1440, 2852 px a 1280 y 729 px a
  390 (la caja con el conteo «0 candidatas · sin escrituras»,
  el texto de ayuda y el botón de descarga sobre su rect).
- **Relevos:** 0 px en recipes a escritorio, 1384 px en
  recipes a 390 y 1384/1384/243 px en simular (la caja del
  vacío honesto bajo el título compartido).
- **Resto:** 1129–1533 px por caso fuera de todo rect elemental
  medido (cabecera y topbar compartidos sobre el título, y el
  suelo del rasterizador: el prototipo local frente a la
  referencia del kit mide 0,0 % a escritorio y 3,486 % en
  recipes a 390 —la captura local del prototipo en móvil difiere
  de su referencia del kit más que el candidato, que mide
  0,914 % contra la misma referencia—).

## Recorridos reales (navegador y SDK contra el binario Rust)

Actor Ilargia sobre la copia de laboratorio del workspace,
servidor `browser` propio del arnés. Cada escritura se contrasta
antes/después desde los ficheros de registro en disco
(`backlog/**/*.md`; los sidecars de propuestas son estado del
servidor, no escrituras de registro, y así se declara):

1. **SDK: simular en dos proyectos sin cambios** —
   `simulateBatchRecipe` sobre HOD (HOD-116, HOD-117) y PK
   (PK-103) por el transporte CLI: `writesPerformed: 0`, 3 ítems
   con tokens, revisiones esperadas/propuestas y planRevision
   registrados, y los registros HOD/PK (`backlog/**/*.md`) byte a
   byte intactos —simular sí crea un sidecar de preview por proyecto
   bajo `backlog/.proposals/previews/` (estado del servidor, ya
   declarado en el recibo), que no es escritura de registro—. En la
   misma pasada: actor ajeno (`FOREIGN_PREVIEW`), token ajeno
   (`FOREIGN_PREVIEW`), destinos intercambiados
   (`RECIPE_PROJECT_MISMATCH`), señal cancelada al simular y al
   aplicar (`RECIPE_CANCELLED`) y modo código sin ejecutor
   aislado (`ISOLATED_EXECUTOR_UNAVAILABLE`): ninguno escribe.
2. **SDK: confirmar solo parte y no repetir** —
   `applyBatchRecipePlan` seleccionando solo PK-103: HOD queda
   intacto, solo cambia el fichero de PK-103 (a «En curso»), la
   reconciliación cuadra (planned 3, selected 1, skipped 2,
   confirmed 1, outOfPlan 0) y repetir la misma confirmación
   devuelve los mismos recibos (`rcpt-fde2…`) sin escribir nada.
3. **GUI: previsualizar, cancelar, preparar y aplicar solo lo
   seleccionado** — en el ámbito «Todos los proyectos» la
   previsualización lista destinos HOD/PK/ND con su límite; en
   el activo, previsualizar no escribe, deseleccionar todo menos
   HOD-116 y cancelar la preparación no emite petición (sin
   tokens, árbol intacto), confirmar acuña el token por destino
   sin tocar registros, la simulación descargada declara
   `escrituras: 0` con HOD-116 seleccionado y el resto no, y
   «Aplicar seleccionadas» deja HOD-116 «En curso» y HOD-117
   «Pendiente» en disco, con el botón deshabilitado tras aplicar.
4. **No repetir éxitos por API** — reaplicar el token de la GUI
   devuelve el mismo recibo persistido (`rcpt-c883…`, misma
   operación y revisión resultante en la revisión releída) y el
   árbol no cambia.
5. **Relevo con cápsula a otro actor** — Ilargia acuña una
   propuesta para HOD-117; Miren la ve en Relevos con su cápsula
   de contexto (`Cápsula ctx-… · HOD-117`), la toma (la propuesta
   aplicada conserva `originalProposerActor: Ilargia`) y la
   aplica: HOD-117 queda «En curso» en disco.
6. **Negativos sin efectos** — aplicar el token de Ilargia como
   Miren sin tomarla: 403 `PREVIEW_TOKEN_NOT_TRANSFERABLE`, sin
   escribir. Aplicarlo en el destino PK cambiado: 404
   `NOT_FOUND`, sin escribir. Mover la revisión de HOD-118 por
   CLI entre la acuñación y la aplicación: el recibo sale
   `rejected`/`TASK_CHANGED`, el título movido se conserva y el
   estado sigue «Pendiente».
7. **Relectura por SDK y CLI** — HOD-116 se relee idéntico
   (id, título y estado) desde el disco, desde `task view
   --json` por CLI y desde `BoardsClient` del SDK
   (`executeDeclarative` sobre su transporte CLI, perfil de
   lectura).

El diff final de registros prueba que solo cambiaron las
fichas de los recorridos en HOD y PK (HOD-116, HOD-117, la
renombrada HOD-118 y PK-103/PK-104 por su creación); la copia
ND quedó byte a byte idéntica.

## Negativos ejecutados

SDK: token ajeno, actor ajeno, destinos intercambiados,
cancelación al simular y al aplicar, y modo código sin ejecutor
(recorrido 1). API: `preview` sin ítems y `apply`/`review` de
tokens inexistentes, propio y cruzado entre proyectos, todos
rechazados sin escribir (`negatives_api` del recibo). GUI:
cancelación de la preparación sin petición (recorrido 3) y
token ajeno/destino cambiado/revisión movida en los recorridos
5–6. El focal Rust persistido cubre además el manifiesto del
bundle a 155 parches con `all_match`
(`capability-traversal.txt`).

## Excepciones (resumen; texto completo en `receipt.json`)

- **Región:** ambas vistas usan el recorte de contenido
  x=[234,W) escritorio / x=[0,W) móvil, y=[0,H) (el rail R9-02
  queda fuera por construcción, como en HDB-327/330/331).
- **Alineación de semilla:** placeholders retirados y
  dependencias entre proyectos restauradas solo en la copia de
  laboratorio (declarado arriba); sin ella, simular diverge por
  candidatas que el prototipo bloquea, medido antes de alinear
  (1,814–3,528 % con 2 candidatas servidas).
- **Límites y selección visibles solo con candidatas:** la
  línea de destinos/límite y las casillas aparecen cuando hay
  ítems; en la captura pristine (0 candidatas) la superficie es
  la del prototipo y su coste se mide en el slice resultado.
- **Relevos:** la caja lista propuestas pendientes de otro
  actor del proyecto activo; la toma ejercitada es la local de
  HDB-328 (la hospedada intransferible no se redefine ni se
  ejercita aquí: NOT_RUN).

## NOT_RUN

- Lector de pantalla real y pintura del anillo de foco en
  píxeles (roles, foco y teclado ejercitados por DOM).
- Navegador real de usuario fuera de Chromium (los recorridos
  corren en el Chromium headless del arnés; no se afirma
  Safari, Firefox ni el navegador instalado de la persona).
- Ejecución de recetas en modo código: el servidor local no
  ofrece ejecutor aislado para la página; el SDK lo exige
  explícito y su ausencia se prueba como negativo
  (`ISOLATED_EXECUTOR_UNAVAILABLE`), sin sustituirla por
  ejecución local.
- Transferencia de reserva de claim como operación: no existe
  en el contrato servido (HDB-324: liberar + reservar por el
  nuevo actor desde Agentes); el relevo de esta página es la
  toma de la propuesta con su cápsula de contexto.
- Recorridos en perfil hospedado (la página es del perfil
  local; con `HODEI_BOARDS_HOSTED_MODE=1` el binario local ni
  arranca y no hay cobertura hospedada ejecutable sobre él).
- Corrección independiente (primera evidencia de R9-21).

## Riesgos

- Las reglas de candidatas espejan `reasons()` del prototipo
  sobre campos servidos: en el proyecto activo una dependencia
  de otro proyecto cuenta como ausente (bloqueante); en «Todos
  los proyectos» el corpus incluye los destinos legibles y un
  destino ilegible aporta cero candidatas.
- Aplicar recorre los destinos en orden y corrobora cada recibo
  contra el persistido: un destino rechazado no revierte los ya
  aplicados (sin transacción distribuida) y el aviso lo declara
  por recibo.
- El límite de 50 operaciones espeja el presupuesto del SDK:
  por encima se previsualizan las primeras 50 por orden del
  corpus, declarado en la línea de destinos.
- El actor es el local autodeclarado del perfil local, el mismo
  de la ficha y de Agentes; cambiarlo re-enlaza los relevos
  visibles sin conceder nada (el servidor revalida token,
  destino y revisión en cada escritura).
