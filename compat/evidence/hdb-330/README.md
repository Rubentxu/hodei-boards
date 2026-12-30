# HDB-330 — Borradores y archivo Studio y evidencia R9-16

Las rutas Studio `drafts` y `archived` dejan de servir las listas
clásicas heredadas y pasan a ser páginas reales del marco Studio,
construidas sobre el ciclo de vida que ya entregó HDB-239, sin
ruta nueva ni tienda paralela:

- `GET /api/drafts` alimenta **Borradores**: botón «Nuevo borrador»
  (abre la ficha de creación en modo borrador, HDB-314/HDB-322) y
  una caja por borrador con «Editar borrador», que abre la ficha
  en modo borrador. Desde esa ficha se guarda el borrador o se
  promueve a tarea («Promover a tarea», parche `0148`); degradar
  sigue siendo el gesto «Pasar a borrador» de la misma ficha.
- El **Archivo** lista por tipo (tareas, documentos, decisiones e
  hitos desde `/api/tasks/archived`, `/api/docs/archived`,
  `/api/decisions/archived` y `/api/milestones/archived`), cada
  fila con su insignia y la acción visible «Restaurar». Encima,
  el botón «Limpiar tareas terminadas» abre la vista previa de la
  limpieza existente (`/api/tasks/cleanup?age=0`): solo la
  confirmación explícita ejecuta (`/api/tasks/cleanup/execute`);
  cancelar no archiva nada.
- Una restauración rechazada (p. ej. por colisión) muestra el
  mensaje del servidor con salida («Cerrar») en la propia página:
  el registro permanece archivado y nada se restaura en otro lugar.
- Con la navegación clásica se conservan las páginas clásicas de
  borradores y papelera (incluido su borrado permanente).

## Qué existía ya y qué se construyó

Ya existía (HDB-239 y anteriores): las rutas locales de borradores
(listar/promover), de archivados y restauración por tipo, la
limpieza con vista previa y ejecución por IDs, el impacto de ciclo
de vida con confirmación de borrado, y la ficha con edición de
borrador (HDB-314/HDB-322) y degradado. No se duplicó nada de eso
ni se añadió backend nuevo.

Se construyó (serie web 148–150, bundle `all_match: true`):

- `0148`: páginas Studio Borradores y Archivo sobre esas rutas.
- `0149`: ajustes medidos en la evidencia (ancho propio del título
  de Archivo, ritmo de cabecera móvil de 12 px, botón de fila
  alineado a la derecha también al envolver, fondo del workspace
  hasta el borde inferior).
- `0150`: la ficha reconoce por su identidad `DRAFT-n` al borrador
  degradado que conserva su estado de flujo, para poder promoverlo
  desde la ficha (medido: sin esto, el gesto volvía a degradar).

## Reproducir

```bash
CARGO_TARGET_DIR=/ruta/a/target-dedicado CARGO_BUILD_JOBS=2 \
  cargo build --release -p hodei-boards -j2
python3 compat/runner/hdb330_receipt.py \
  --binary /ruta/a/target-dedicado/release/hodei-boards
python3 compat/runner/hdb330_receipt.py --verify compat/evidence/hdb-330/receipt.json
python3 compat/runner/hdb330_receipt.py --self-test
```

El bundle web se reconstruye desde el checkout del oráculo con
`scripts/rebuild_web_bundle.py --oracle <checkout> --write-assets`
(serie de 150 parches, `all_match: true`). Los focales Rust se
corrieron con `-j2` y su salida íntegra quedó en esta carpeta:
`lifecycle-impact.txt` (2), `lifecycle-s10.txt` (3),
`task-lifecycle.txt` (10) y `capability-traversal.txt` (s24, con el
conteo a 150 parches).

Nota de semilla: la semilla compartida archiva placeholders de
numeración (`R9-01 placeholder N`) que el prototipo no tiene; el
arnés los retira solo de la copia de laboratorio antes de capturar
(105 ficheros, declarado en `seed.placeholder_alignment` del
recibo), dejando como único archivado HOD-115, igual que la semilla
del kit.

## Veredictos (separados)

- **Integridad del arnés: PASS** — referencias del kit por SHA,
  semilla/CLI, determinismo run1/run2 (Δ 0,0 en los seis casos),
  recorridos ejecutados, negativos detectados y árbol de
  laboratorio acotado.
- **Veredicto de producto: PASS.** Los seis casos R9-16 quedan
  dentro de la tolerancia numérica y cumplen bordes y colores
  planos. La tabla cita la **corrida persistida (run2)** de este
  recibo: las PNG `drafts-*` y `archive-*` guardadas aquí son la
  corrida 2, y run1 mide idéntico en los seis (determinismo
  Δ 0,0 en el recibo). Las PNG de run1 **no** están persistidas
  en esta carpeta: el runner solo copia a la evidencia las PNG
  de run2, y las de run1 quedaron en el directorio temporal de
  la corrida, ya retirado. El Δ 0,0 descansa, por tanto, solo
  en el recibo (`visual.determinism` de `receipt.json`), no en
  PNG conservadas de run1; no se afirma lo contrario.

| Estado | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| drafts | 0,137 % (1485 px) PASS | 0,197 % (1486 px) PASS | 0,451 % (1485 px) PASS |
| archive | 0,014 % (148 px) PASS | 0,020 % (148 px) PASS | 0,045 % (148 px) PASS |

Nota de terminología: el «PASS» de la tabla es el veredicto
agregado de producto definido en el arnés (los seis casos en
`REQUIERE_REVISION`, sin fallos de recorridos y con el árbol
limpio), no el veredicto por caso del arnés, que es
`REQUIERE_REVISION` en los seis casos y en ambas corridas por
diseño (exceso ≤ 1 % con bordes y planos en tolerancia).

Bordes máximos: 0,0 px en los seis casos (tolerancia 4/6). Planos:
0 en los seis. Slices con suma y resto que cuadran en los seis
casos (identidad del arnés). El suelo del rasterizador (prototipo
local frente a referencia del kit) mide 0 en los seis casos.

Atribución del exceso (slices de run1, con mascara y en crudo en el
recibo):

- **Borradores, slice tarjeta: 1337 px en los tres tamaños.** La ID
  servida del borrador de la semilla es la asignada por el almacén
  de borradores (`DRAFT-1`), no la clave de semilla `HOD-114` del
  prototipo (que nombra el registro sin asignarle una tarea). La
  diferencia de glifos de esa ID y el desplazamiento del texto que
  la sigue viven en ese slice; título y «Editar borrador»
  miden 0 en los tres tamaños, y «Nuevo borrador» mide 0 en
  1440 y 390 (1 px en 1280; véase el resto). Rust conserva la
  autoridad de la ID asignada.
- **Resto: 148 px en los seis casos**, fuera de todo rect medido:
  son 118 px de la píldora del topbar compartido («Modo local»
  servido frente a «Demo local» de demostración) más 30 px en
  los bordes de los botones-icono del topbar (deshacer, rehacer
  y luna aparecen enmarcados en el candidato). Las bandas
  «resto» miden 0 tras el fondo del workspace del parche `0149`.
  En drafts-1280 el total es 1486 px y no 1485 porque el slice
  «nuevo» mide 1 px allí (0 en 1440 y 390); el resto sigue
  siendo 148 px también en ese caso.
- Archivo mide solo ese resto de 148 px: limpieza, insignia,
  «Restaurar» y tarjeta miden 0 a 1440×900.

## Recorridos reales (navegador contra el binario Rust)

Actor Ilargia sobre la copia de laboratorio del workspace,
servidor `browser` propio del arnés. Los IDs y vínculos se
comparan desde el frontmatter en disco antes y después de cada
movimiento (oráculo independiente de la API):

1. **Nuevo borrador y promover** — «Nuevo borrador» crea
   «Borrador temporal HDB-330» (DRAFT-2) desde la ficha; abrirlo y
   pulsar «Promover a tarea» lo deja como tarea HOD-116 en el
   tablero (estado Pendiente), fuera de Borradores.
2. **Degradar y promover (HOD-103)** — «Pasar a borrador» con
   confirmación lo mueve a borradores como DRAFT-2 (ID nuevo, el
   HOD-103 liberado desaparece de tareas) conservando título,
   dependencias `[]` y documentación `[doc-1]`; promoverlo crea
   la tarea HOD-117 con los mismos vínculos. Sin el parche `0150`
   este último gesto volvía a degradar: el borrador degradado
   conserva su estado de flujo (`Pendiente`) en la carpeta de
   borradores.
3. **Archivar y restaurar tarea (HOD-105)** — desde su ficha
   («Archivar» + confirmación) aparece en Archivo con insignia
   HOD-105; «Restaurar» la devuelve con la misma ID y los mismos
   vínculos (`[doc-1]`), con aviso «Registro restaurado».
4. **Archivar y restaurar documento (doc-2)** — desde
   Documentación («Protocolo de relevo entre agentes») aparece en
   Archivo con insignia doc-2; al restaurar, HOD-108 conserva su
   enlace `[doc-2]`.
5. **Archivar y restaurar decisión (decision-1)** — desde
   Decisiones («Conservar Markdown como fuente de verdad»)
   aparece en Archivo con insignia decision-1; al restaurar,
   HOD-101 conserva su enlace `[decision-1]`.
6. **Archivar y restaurar hito (m-1)** — hito creado por CLI en la
   copia («Hito temporal HDB-330»), archivado desde Planificación
   con confirmación; en Archivo luce la insignia «Hito» y al
   restaurar conserva la ID m-1.
7. **Limpieza cancelada no borra** — la vista previa (edad 0)
   lista HOD-107, HOD-108 y HOD-109; «Cancelar» cierra el panel y
   las tres tareas quedan byte a byte intactas (SHA antes/después)
   y el listado de archivados no cambia.
8. **Limpieza confirmada archiva** — la misma confirmación archiva
   exactamente las tres de la vista previa («Successfully archived
   3 of 3 tasks.») y HOD-107 se restaura desde Archivo.
9. **Colisión de ID al restaurar (HOD-115)** — con una copia del
   fichero archivado plantada en el tablero (misma ID en dos
   ficheros), «Restaurar» es rechazado con el mensaje del servidor
   («Task ID HOD-115 is ambiguous; 2 files match: …»); «Cerrar» es
   la salida, la fila permanece en Archivo, el fichero archivado y
   el plantado quedan intactos y nada aparece en la copia PK.
   Retirada la plantación, la misma restauración tiene éxito.

## Negativos ejecutados

API: promover un borrador inexistente (404), restaurar una tarea
activa (400 «is not archived»), archivar una tarea inexistente
(404), ejecutar la limpieza sin `taskIds` (400), vista previa sin
edad (400) y restaurar un documento inexistente (404); el fichero
de HOD-105 no cambia. El diff de árbol de los recorridos prueba
que solo cambió la copia HOD (10 rutas: movimientos entre sus
carpetas `backlog/`); las copias PK y ND quedaron byte a byte
idénticas. Los focales Rust persistidos cubren además el ciclo
completo por tipo con relectura independiente
(`lifecycle-impact.txt`), el impacto HTTP y el hito
(`lifecycle-s10.txt`), el ciclo de vida de tareas y borradores
(`task-lifecycle.txt`) y el manifiesto del bundle a 150 parches
con `all_match` (`capability-traversal.txt`).

## Excepciones (resumen; texto completo en `receipt.json`)

- **Regiones:** ambas vistas en el recorte de contenido
  x=[234,W) escritorio / x=[0,W) móvil (el rail R9-02 queda fuera
  por construcción).
- **ID de borrador:** el slice tarjeta de Borradores (1337 px en
  los tres tamaños) es la ID asignada `DRAFT-1` frente a la clave
  de semilla `HOD-114` del prototipo; nada convierte ese coste en
  otro veredicto: los tres tamaños quedan dentro del 1 %.
- **Resto de 148 px:** 118 px de la píldora del topbar compartido
  («Modo local» frente a «Demo local») más 30 px en los bordes
  de los botones-icono del topbar (deshacer, rehacer y luna
  enmarcados en el candidato), fuera de los rects medidos e
  idéntico en los seis casos.

## NOT_RUN

- Lector de pantalla real y pintura del anillo de foco en píxeles
  (roles, foco y teclado ejercitados por DOM).
- Navegador real de usuario fuera de Chromium (los recorridos
  corren en el Chromium headless del arnés; no se afirma Safari,
  Firefox ni el navegador instalado de la persona).
- Recorridos en perfil hospedado (las páginas son del perfil
  local; con `HODEI_BOARDS_HOSTED_MODE=1` el binario local ni
  arranca, así que no hay cobertura hospedada ejecutable sobre el
  binario y no se afirma).
- Corrección independiente (primera evidencia de R9-16).

## Riesgos

- Promover asigna un ID de tarea nuevo y degradar libera el ID de
  tarea a cambio de uno de borrador: los enlaces entrantes a la ID
  liberada se limpian en los registros que la nombran; la
  comparación antes/después cubre los vínculos del registro movido
  y declara la liberación en lugar de fingir identidad continua.
- El botón de limpieza Studio usa la vista previa de edad 0 (todas
  las terminales activas); el selector de edad por antigüedad sigue
  en la limpieza de la navegación clásica.
- Restaurar un hito no reasigna por sí solo las tareas que lo
  referenciaban si fueron movidas mientras tanto; la restauración
  con destino ocupado se rechaza sin reubicar el registro.
- El actor de las acciones es el actor local autodeclarado del
  perfil local, el mismo de la ficha y de las demás páginas Studio.
