# HDB-340 — Devolver el foco al botón Buscar al cerrar el panel de búsqueda con Escape

El panel lateral de búsqueda (`SearchDialog`, entregado por HDB-310,
parche `0039`) se abre bien por teclado, pero al cerrarse con Escape el
foco quedaba en `BODY` en vez de volver al botón Buscar que lo abrió.
Medido dos veces: arnés de HDB-334 y revisor goldfish independiente en
frío (el de HDB-339 abrió el panel con Ctrl+K y 18 hits, y al cerrar
con Escape el foco cayó a `BODY`).

Dónde se perdía el foco: `closeSearch`
(`SideNavigation.tsx`, parche `0013` + `0015`) ya devolvía el foco al
trigger clásico (`searchTriggerRef`) y después al abridor registrado
(`searchOpenerRef` = `document.activeElement` al abrir). En modo Studio
expandido el trigger clásico no está montado (null), y abierto con
Ctrl+K desde el tablero el abridor registrado es `<body>`: enfocarlo
es un no-op. El propio `Modal` restaura su `previouslyFocused` al
desmontar —también `<body>` en este camino— y tampoco mueve nada.
Resultado: `document.activeElement` = `BODY` tras Escape.

Ojo con el alcance histórico: la clase «Ctrl+K no respondió sobre el
tablero de HOD en ese arnés» de HDB-316 sigue **UNKNOWN**. En este
arnés Ctrl+K abrió el panel (18 hits), como en los dos arneses
recientes; esa observación queda acotada a este arnés y no cierra ni
reabre la clase (declarado en `not_run` del recibo).

## Corrección (parche web `0161`, propietario `SideNavigation.tsx`)

Corrección mínima en el dueño del cierre, reutilizando el patrón
existente sin sistema nuevo: `closeSearch` + la regla «el cuerpo
cuenta como sin abridor» del parche `0040` (retorno de foco de la
ficha vía `TaskPageLayer`). Ahora:

1. `searchTriggerRef` conectado → foco al trigger (0013, sin cambio).
2. Abridor real conectado y distinto de `document.body` → foco al
   abridor (0015, sin cambio).
3. Sin abridor usable (body o desconectado) → foco al botón Buscar de
   la cabecera Studio (`[data-testid="studio-search-open"]`,
   HDB-310).

Todas las vías de cierre pasan por `closeSearch` (Escape del campo y
del `Modal`, botón Cerrar, clic en overlay, clic en resultado,
sugerencia de sección), así que el retorno cubre cada cierre. En el
camino Ctrl+K-desde-BODY la restauración del `Modal` apunta al mismo
`<body>` y sigue siendo no-op, por lo que el foco de `closeSearch` se
mantiene. La trampa de Tab del panel no se toca: es la preexistente
del `Modal` (captura en documento) y se mide tal cual sale abajo.

Serie web: 161 parches (0161 nuevo, sin renumerar), bundle
reconstruido con `all_match: true`, NOTICE.md y el conteo de
`capability_traversal` (160 → 161) actualizados en el mismo commit que
el parche (`edd8a459`).

## Evidencia por teclado (secuencia exacta del defecto, parada a parada)

Arnés: `compat/runner/hdb340_receipt.py` sobre el binario build-once,
Chromium headless, tablero del proyecto HOD. Secuencias reales con
eventos de teclado (sin `focus()` DOM en lo medido); el foco se lee en
crudo de `document.activeElement` (`_raw_active`) y con `getComputedStyle`
(`_focused`).

- **`ctrlk_escape_return` (la secuencia que detectó el defecto)**:
  página recién cargada, `document.activeElement` = `BODY` →
  Ctrl+K abre el panel (18 hits visibles) con el foco en
  `global-search-input` dentro de `.studio-search-panel` → Escape
  cierra el panel y deja
  `document.activeElement = BUTTON[data-testid=studio-search-open]`
  (aria `Buscar`). **PASS.**
- **`ctrlk_tab_cycle`**: Ctrl+K y 20 Tab reales hasta volver al input:
  las 18 sugerencias (`studio-search-section-*`), `Cerrar` y de vuelta
  a `global-search-input`; las 20 paradas dentro del panel (trampa del
  `Modal` preexistente, medida tal cual), y Escape devuelve el foco al
  botón Buscar. **PASS.** Observación declarada: el Tab sí recorre
  las sugerencias enlazadas y cicla por la trampa del `Modal`; esta
  tarea no añade trampa alguna (no hacía falta: ya existía y funciona).
- **`button_keyboard_escape`**: 23 Tab hasta el botón Buscar de la
  cabecera, Enter abre con el foco en el input, Escape devuelve el
  foco a ese mismo botón (camino del abridor de 0015, sin cambio).
  **PASS.**
- **`close_via_cerrar`**: Ctrl+K, 19 Tab hasta `Cerrar` (aria-label
  `Cerrar`), Enter cierra y el foco vuelve al botón Buscar. **PASS.**
- **`close_via_overlay`** (vía puntero, declarada como tal): clic en
  el overlay (40,450) cierra y el foco queda en el botón Buscar.
  **PASS.**
- **`close_via_enter_result`**: Ctrl+K, se teclea el id asignado de
  HOD-101 y Enter abre el resultado:
  `…/board` → `…/board?task=HOD-101`, el panel desaparece dentro de la
  navegación y el foco pasa a ser el panel de la ficha
  (`studio-task-panel`, role dialog) — la página de tarea es dueña del
  foco tras navegar (contrato de `SearchDialog`), registrado en crudo
  sin exigir el botón en esta vía. **PASS** (cierre + navegación).
- **`clear_path_inventory`**: inventario DOM de botones dentro del
  panel abierto: solo `Cerrar`. No existe botón «Limpiar» dedicado ni
  cierre-al-limpiar: el clear nativo del input `type=search` vacía el
  texto sin cerrar (su clic es NOT_RUN, pseudo-elemento sin selector).
  Todas las vías reales de cierre pasan por `closeSearch`. **PASS.**

Sin errores de página en ninguna secuencia (`page_errors: []`). Árbol
de accesibilidad con el panel abierto (sustituto del lector real):
687 nodos, 461 con nombre, 1 `dialog`, 1 `combobox` principal visible
en el resumen registrado en el recibo.

## Delta visual en `buscar` (medido contra HDB-334)

Capturas frescas en dos corridas (determinismo 0,0 pp entre ellas) a
1440×900 / 1280×720 / 390×844, presupuesto de píxeles contra las
referencias del kit en la región de HDB-334 y delta píxel a píxel
contra los PNG persistidos de HDB-334:

| Tamaño | Fresco (pp) | HDB-334 (pp) | Delta (pp) | Píxeles >32 vs HDB-334 | Veredicto |
| --- | --- | --- | --- | --- | --- |
| 1440×900 | 0,43 | 0,43 | 0,0 | 0 | REQUIERE_REVISION |
| 1280×720 | 0,462 | 0,462 | 0,0 | 0 | REQUIERE_REVISION |
| 390×844 | 0,01 | 0,01 | 0,0 | 0 | REQUIERE_REVISION |

El porcentaje sobre umbral no se mueve en ningún tamaño y ningún
píxel supera el umbral de diferencia frente a las capturas de
HDB-334 (byte-idéntica a 390; a 1440/1280 difieren solo bajo umbral).
El veredicto heredado `REQUIERE_REVISION` se conserva tal cual: ningún
FAIL heredado se convierte en PASS ni viceversa. Bordes/planos
heredados de HDB-310 (0/0) declarados, nunca repintados.

## Reproducir

```bash
free -h   # MemAvailable debe ser >= 20 GiB antes de cada corrida
CARGO_TARGET_DIR=<target-dedicado> CARGO_BUILD_JOBS=2 \
  python3 scripts/build_once.py --repo . --expect-sha <sha-del-parche> \
  --receipt <build-once-receipt.json>
HDB340_BUILD_ONCE=<build-once-receipt.json> \
  python3 compat/runner/hdb340_receipt.py \
  --binary <binario-build-once> --strict-product
python3 compat/runner/hdb340_receipt.py --verify compat/evidence/hdb-340/receipt.json
python3 compat/runner/hdb340_receipt.py --self-test
```

Códigos de salida: `0` integridad del arnés en PASS (con
`--strict-product`, también exige veredicto de producto PASS), `1`
fallo de integridad, `2` BLOCKED (binario/kit/navegador no disponibles).

## Focales Rust

`cargo test -j2 --test capability_traversal` en verde (9/9) con el
conteo a 161 parches en el mismo commit que el bundle; salida en
`capability-traversal.txt`. Sin `cargo test` del workspace.

## Cierre ejecutado (puertas de memoria y secuencia real)

MemAvailable medida antes de cada paso (≥ 20 GiB en todas): rebuild
del bundle, build-once (artefacto `4c531c32…` desde fuente limpia
`edd8a459`, recibo persistido en `build-once-receipt.json` con SHA,
no NOT_FOUND), focal `-j2` (9/9) y corrida completa del arnés
(veredicto de producto PASS, integridad PASS, `--verify` y
`--self-test` en verde con salida en `verify.txt` / `self-test.txt`).
El binario se copió a un temporal en disco grande
(`/var/mnt/DiscoAgentic/hdb340-bin/`) porque `/tmp` está al 67 %; los
servidores del arnés se paran con el propio arnés (verificado el cwd
antes de cualquier señal; ningún servidor ajeno tocado). Builds
ajenos concurrentes (rustc en `/var/tmp/mcode-781`) intactos: máximo
una build propia con `-j2` en cada paso.

## NOT_RUN declarados

- **Lector de pantalla real** (recorrido hablado del panel): sin canal
  de captura de voz en el arnés headless (Orca presente, no conducido;
  misma causa que HDB-334/HDB-339). Sustituto: árbol AX de Chromium
  por CDP con el panel abierto + roles/nombres DOM.
- **Pintura en píxeles del anillo de foco**: medido a nivel de estilo
  computado por parada; los píxeles del anillo no se segmentan.
- **Navegador fuera de Chromium headless**: solo Chromium headless de
  Playwright ejercitado; ningún Safari/Firefox reclamado.
- **Clase histórica HDB-316**: UNKNOWN, acotada a la observación de
  este arnés (arriba); no se cierra ni se reabre.
- **Revisión en frío independiente del parche 0161**: pendiente; la
  medición del defecto viene de HDB-334 y su goldfish, y la corrección
  se mide aquí parada a parada.
- **Clic en el clear nativo del input**: pseudo-elemento
  `::-webkit-search-cancel-button` sin selector; además no cierra el
  panel. Inventario de botones registrado en su lugar.

## Veredictos (separados)

- **Integridad del arnés**: PASS (kit verificado, semilla/CLI sin
  mismatches en ambas corridas, determinismo run1/run2, aislamiento:
  backlog del usuario y worktree intactos fuera de esta evidencia).
- **Producto HDB-340**: PASS (Escape por Ctrl+K devuelve el foco al
  botón Buscar en `document.activeElement`; Tab cicla dentro del panel
  por la trampa preexistente del `Modal`; Cerrar, overlay y
  abridor-por-botón también devuelven al botón; Enter-en-resultado
  cierra dentro de la navegación con el foco registrado en crudo;
  visual `buscar` sin empeorar frente a HDB-334: 0,0 pp por tamaño).
- **Pendiente declarado**: revisión en frío de 0161; clase HDB-316
  UNKNOWN intacta.
