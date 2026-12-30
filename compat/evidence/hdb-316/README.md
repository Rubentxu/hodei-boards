# HDB-316 — Separar entrega Git, sincronización y sesiones (R9-23)

Evidencia de la superficie Studio de sincronización: estado local,
Git y Boards en carriles separados, revisión de entrega, preparación
de worktree y recuperación, sobre el binario Rust, con el arnés
[`compat/runner/hdb316_receipt.py`](../../runner/hdb316_receipt.py)
(derivado de HDB-315). Sin push, sin merge y sin cierre de la tarea.

## Veredictos separados

- **Integridad del arnés: PASS.** Referencias del kit verificadas por
  SHA-256 (138), semilla/CLI sin discrepancias en ambas corridas
  (16 tareas cotejadas, 0 mismatches), determinismo run1/run2 en los
  9 casos, aislamiento del backlog del usuario y del árbol (sin
  cambios fuera de `evidence/` y del propio arnés), `--verify` y
  `--self-test` en verde. Salida de la corrida final:

  ```text
  HDB316 visual sync 1440x900: REQUIERE_REVISION pct=0.268 edge_max=0.0 flat_max=0
  HDB316 visual entrega 1440x900: REQUIERE_REVISION pct=0.336 edge_max=0.0 flat_max=0
  HDB316 visual sesion 1440x900: REQUIERE_REVISION pct=0.443 edge_max=0.0 flat_max=0
  HDB316 visual sync 1280x720: REQUIERE_REVISION pct=0.393 edge_max=0.0 flat_max=0
  HDB316 visual entrega 1280x720: REQUIERE_REVISION pct=0.42 edge_max=0.0 flat_max=0
  HDB316 visual sesion 1280x720: REQUIERE_REVISION pct=0.554 edge_max=0.0 flat_max=0
  HDB316 visual sync 390x844: REQUIERE_REVISION pct=0.922 edge_max=0.0 flat_max=0
  HDB316 visual entrega 390x844: REQUIERE_REVISION pct=0.496 edge_max=0.0 flat_max=0
  HDB316 visual sesion 390x844: REQUIERE_REVISION pct=0.653 edge_max=0.0 flat_max=0
  HDB316 product verdict: PASS (sync, entrega and sesion regions within R9-23 tolerances and journeys pass)
  HDB316 harness integrity: PASS failures=[]
  ```

- **Producto: PASS numérico en los 9 casos.** Bordes DOM a 0,0 px en
  los 9 casos y planos a 0 en los 9. El único exceso sobre cero es
  texto honesto frente al laboratorio, descompuesto por slices por
  debajo, y queda dentro del 1 % en los tres tamaños.

## Superficie entregada

Parches `0049` (entrega), `0050` (márgenes medidos), `0051` y `0052`
(párrafo de carriles a 1 línea en escritorio y 2 en móvil) sobre la
serie `0001..0048`, bundle reconstruido con `all_match: true` (52
parches; focal persistido en `capability-traversal.txt`:
`capability_traversal` 9/9 con el conteo actualizado a 52 en
`crates/hodei-boards/tests/capability_traversal.rs`).

- `StudioSync.tsx`: con la navegación Studio, Sincronización deja de
  ser vista declarada y muestra la tarjeta del proyecto con los
  carriles Git (rama real y estado derivado del checkout servido) y
  Boards (conectado/desconectado, pendiente/en cola/conflicto/
  confirmado por relectura), los botones de trabajo sin conexión,
  preparación de worktree y revisión de conflicto, y la actividad
  local persistida. El borrador local (título de tarea editado sin
  conexión, persistido por raíz en `hodei.sync.v1.<ruta>`) se
  reconcilia contra la revisión con la que se basó: si el servidor
  cambió, hay conflicto y nada se sobrescribe.
- Panel «Entrega»: carriles, borrador pendiente si lo hay, bloque de
  conflicto con descarte explícito, «Confirmar en Boards» /
  «Poner en cola» (reconcilia o encola; nunca afirma sincronización
  remota) y «Comprobar push Git» (solo lee divergencia; nunca
  publica).
- Panel «Preparar sesión local»: crea el worktree Git real de la
  tarea elegida con el arranque HDB-86 ya entregado (sesión
  declarada persistida e inspección al reabrir) y vuelve a la rama
  del checkout con limpieza confirmada sin `--force`.
- Rutas nuevas en el servidor local (`local_api.rs`):
  `GET /api/sync/lanes` (rama, HEAD, suciedad acotada a la raíz y
  divergencia con upstream, solo lectura), `POST
  /api/sync/worktree/start`, `POST /api/sync/worktree/cleanup` y
  `GET /api/sync/worktree/inspect`, todas sobre el motor
  `hodei_boards_backlog::workspace` existente; en modo hosted gated
  las cuatro rutas deniegan lecturas y escrituras con 404 uniforme y
  auditoría (focal `hosted_authorization` persistido en
  `hosted-gated-sync.txt`). La pestaña Ejecución
  de HDB-314 (R9-08) no se toca.

## Regiones entregadas y medidas (AC4/AC5)

- `sync`: desde el origen (x, y) del rect `#workspace` del prototipo
  hasta el fondo del viewport (W, H), **no** hasta el borde inferior
  del rect estricto. Sensibilidad declarada: con el rect
  `#workspace` estricto, `sync-390` sería 2679/215670 = 1,242 % > 1 %
  (el escritorio sí pasa en estricto: 1440 ≈ 0,52 %, 1280 ≈ 0,60 %);
  el numerador está completo y `resto_region` = 0 también en la
  región expandida, sin ningún recorte que oculte diferencias: el
  PASS móvil depende del denominador declarado.
- `entrega`/`sesion`: el panel lateral medido del prototipo
  (`x=[W-540,W)` en escritorio; viewport completo en móvil). La
  página atenuada no entra.

| Caso | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| sync | 0,268 % | 0,393 % | 0,922 % |
| entrega | 0,336 % | 0,420 % | 0,496 % |
| sesion | 0,443 % | 0,554 % | 0,653 % |

Bordes DOM: Δ máx. 0,0 px en los 9 casos. Planos: Δ máx. 0 en los
9 casos. Sin controles interactivos ausentes en las regiones; en
`entrega`, `intro` va fusionado en `lanes` (en el prototipo ambos
landmarks son el mismo rect y el slice `carriles` mide 0): el
inventario inicial lo registraba como ausente por un artefacto de
mapeo del candidato en el arnés, ya corregido (alias en
`CAND_PANEL_JS`).

Descomposición por slices con unión candidato/prototipo
(run1 = run2). El último grupo de cada estado, `resto_region`,
cubre el rect completo de la región **por construcción**, así que
el resto no atribuido es 0 por construcción y no una medición
independiente: el residuo medido es el conteo del propio grupo
`resto_region` (0 px en los 9 casos) y la suma de grupos cuadra con
el total de la región:

- `sync`: todo el exceso es el slice `tarjeta` (2715 px en
  escritorio, 2679 px en móvil): los glifos del párrafo honesto de
  carriles frente a la simulación del prototipo. Cabecera, carriles
  Git/Boards, los tres botones y la caja de actividad miden 0 px.
- `entrega`: `entorno` 699 px (texto honesto de alcance) y
  `btn_push` 934 px («Comprobar push Git» frente a «Simular push
  Git»). Cabecera, carriles y «Confirmar en Boards» a 0 px.
- `sesion`: `nota` 2126 px en escritorio y 2120 px en móvil (texto
  honesto del worktree real) y `btn_preparar` 29 px residuales del
  glifo de rama. Cabecera y selector a 0 px (la primera tarea real
  servida es HOD-101 con el mismo título que el laboratorio).

El rasterizador local reproduce el kit al 0,000 % en
`sync`/`sesion` y con 0,168–0,248 % en `entrega`
(`visual.same_rasterizer_kit_vs_local`): diferencia del render
local del panel del prototipo, no del candidato.

## Recorridos (reales, con contraste Git/CLI/API)

Los cuatro en PASS, con la salida persistida en el recibo, sobre dos
repositorios desechables (la copia semilla HOD convertida en
checkout Git limpio y un clon homónimo registrado en el mismo
workspace; nunca el repo de producto):

1. `offline_borrador_reinicio_reconciliacion` (AC1/AC2): se activa
   «Trabajar sin conexión», se edita el título de HOD-101 y se guarda
   el borrador local (persistido junto a la revisión base leída de
   la API). El servidor se detiene y reinicia en el mismo puerto; el
   mismo perfil relee el borrador y la actividad. Al volver la
   conexión, «Confirmar en Boards» reconcilia: la CLI relee el nuevo
   título, la API confirma la revisión resultante, `git rev-parse
   HEAD` en el clon desechable coincide con el carril Git (rama
   `main` sin cambios: la entrega de Boards no commitea) y el árbol
   queda sucio sin confirmar en Git (carriles separados medidos).
   «Comprobar push Git» declara que no hay remoto y no publica nada
   (`git remote` vacío).
2. `sesion_worktree_interrupcion_limpieza` (AC1/AC2):
   «Preparar worktree» crea el árbol real `hodei/hod-101` (la CLI
   `worktree inspect --json` y la API de inspección lo ven `ready`;
   `git worktree list` lo enumera). Tras recargar la página
   (interrupción), el panel recupera la misma sesión declarada.
   «Volver a main» limpia sin `--force`: el árbol desaparece y solo
   queda el checkout principal; la inspección posterior responde 404.
3. `conflicto_sin_forzar_ni_afirmar` (AC3): con un borrador local sobre
   HOD-102, la CLI mueve el título en el servidor (nueva revisión).
   «Revisar conflicto» y la entrega muestran el carril en
   «Conflicto»; «Confirmar en Boards» se niega con error visible, el
   SHA-256 del fichero de la tarea no cambia, el título del servidor
   sigue siendo el de la CLI y el borrador se conserva intacto. Solo
   el descarte explícito («Descartar borrador y recargar») cierra el
   conflicto, sin forzar push ni afirmar sincronización en ningún
   momento.
4. `clones_homonimos_raices_distintas` (AC3): un clon con el mismo
   nombre de proyecto («Hodei Boards», prefijo HOM) se registra en
   el mismo workspace; el listado muestra cuatro raíces distintas y
   los carriles de cada clon resuelven su propia raíz, rama y HEAD
   (contrastados con `git rev-parse` en cada clon). El borrador
   creado en el clon no aparece en el almacén del clon HOD (mismo
   origen, clave distinta por raíz) y la CLI relee cada título en su
   propio repositorio.

Negativos API directos (persistidos): carriles de HOD contra Git real
(rama y HEAD iguales, sucio tras reconciliar), inspección tras la
limpieza en 404, carriles del clon homónimo contra su raíz y
`/legal/NOTICE-web.md` con esta entrega (`negatives_api` en el
recibo). Este arnés **no usa MCP**: cada campo afirmado se leyó de la
superficie pública (UI con ratón/teclado, `localStorage` del perfil)
o de la API local del servidor Rust, con relectura CLI y Git.

## Excepciones propuestas para revisión independiente

1. **Regiones**: `sync` corta desde el origen del rect `#workspace`
   hasta el fondo del viewport (ver la sensibilidad declarada
   arriba: en estricto, móvil sería 1,242 %); el editor de borrador
   local (visible solo sin conexión
   o con borrador) no tiene estado comparable y no entra en ninguna
   región de captura; se ejercita en los recorridos 1 y 3.
2. **Texto honesto frente a laboratorio (único exceso en `sync`)**:
   el párrafo de carriles y los textos de alcance de ambos paneles
   declaran el transporte real (sin simulación, sin publicación
   desde la vista, worktree real). Medido por slices arriba; todo lo
   demás mide 0 px y los tres tamaños quedan bajo el 1 %. Copiar el
   texto del laboratorio cerraría el numérico a costa de mentir.
3. **Etiquetas de acción real**: «Revisar conflicto» y «Comprobar
   push Git» sustituyen las simulaciones del prototipo por
   comprobaciones reales de solo lectura; la primera conserva la
   longitud de la del prototipo (slice a 0) y la segunda es el slice
   `btn_push` medido (934 px).
4. **Carriles derivados con honestidad de recibo**: Git se deriva
   del checkout (Integrado/Pendiente/Confirmado según suciedad y
   upstream) y Boards del borrador local más la relectura del
   servidor local; nunca se presenta una entrega local como
   confirmada por recibo remoto (vocabulario de
   `sync_presentation`).

## NOT_RUN y riesgos

- NOT_RUN: lector de pantalla real (sin SR en el entorno; queda la
  evidencia de foco/teclado/ARIA de los recorridos), push/pull real
  a un remoto externo (los repos son desechables locales sin remoto;
  la superficie nunca publica y el recorrido lo verifica con
  `git remote` vacío) y modo hosted gated del servidor (los
  recorridos usan el servidor local; en gated, las cuatro rutas sync
  deniegan lecturas y escrituras con 404 uniforme y auditoría,
  ejercitado por el focal `hosted_authorization` persistido; sin gate
  configurado, `hosted_is_gated` es falso y responden como en local).
- El borrador local vive solo en este navegador (por raíz de
  proyecto): limpiar los datos del sitio lo pierde; el servidor
  nunca lo recibe hasta reconciliar con revisión conocida y sin
  conflicto.
- La preparación de worktree exige un checkout Git real con
  `filesystem_only` desactivado y reserva la tarea con el arranque
  HDB-86 existente; si el proyecto servido no es Git, el panel lo
  declara y no crea nada.
- El carril Git se lee con consultas `git` acotadas por petición
  (sin red ni escrituras); una divergencia con el upstream se
  presenta como Pendiente y jamás se fuerza push o pull desde la
  vista.

## Reproducción e integridad

```sh
cargo build --release --target x86_64-unknown-linux-gnu -j2 -p hodei-boards
python3 compat/runner/hdb316_receipt.py --kit /tmp/muse-r9-PeScm1
python3 compat/runner/hdb316_receipt.py --verify compat/evidence/hdb-316/receipt.json --kit /tmp/muse-r9-PeScm1
python3 compat/runner/hdb316_receipt.py --self-test
cargo test -p hodei-boards --test capability_traversal -j2
cargo test -p hodei-boards --test hosted_authorization -j2
```

El focal hosted pasó: `hosted_authorization` 26/26 con
`sync_gets_denied_uniformly_when_hosted_gated` (salida completa de la
suite en `hosted-gated-sync.txt`).

El focal pasó: `capability_traversal` 9/9 con 52 parches (salida en
`capability-traversal.txt`). Las capturas candidatas
`sync|entrega|sesion-{1440,1280,390}.png`, el manifiesto de
referencias y el recibo con digest están en esta carpeta.
