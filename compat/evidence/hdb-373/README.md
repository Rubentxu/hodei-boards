# Evidencia HDB-373 — replica local-first y presupuestos de arranque

Sonda real de navegador: `scripts/hdb373_browser_probe.mjs` sobre el
binario de este worktree (`browser --port <efimero> --host 127.0.0.1`),
corpus sintetico de 6 tareas, Chromium headless shell (Playwright
1.66.0-alpha-2026-11-18, revision de navegador 1260 cacheada).
Ficheros: `probe-desktop.json` (1440x900) y `probe-mobile.json`
(390x844 tactil). Son salidas literales de la sonda; el puerto es el
efimero asignado en la ejecucion.

Los ficheros actuales son la reejecucion del corrector (parche 0173)
sobre el binario reconstruido, con el mismo arnes y el mismo corpus
de 6 tareas; `PLAYWRIGHT_CHROMIUM_PATH` fijo la revision 1260
cacheada. La sonda node no se modifico.

## Medido (lectura honesta, corpus de 6 tareas en loopback)

| Presupuesto AC#3 | Escritorio | Movil emulado | Veredicto |
| --- | --- | --- | --- |
| JS inicial decodificado <= 2 MiB | 7.919.353 B | 7.919.353 B | NO CUMPLIDO (chunk unico estructural; dividir por rutas exige cambiar el build del oraculo y el supuesto de chunk unico del rebuild: fuera del alcance refinado) |
| LCP <= 2,5 s | 872 ms | 948 ms | Cumplido en este corpus minusculo y loopback; no extrapolable a 100.000 tareas |
| INP <= 200 ms | null | null | NOT_RUN: el headless shell no entrego entradas event-timing pese a clic real forzado sobre tarjeta |
| Sin `/api/tasks` ni `/api/search` pelados | 0 peticiones | 0 peticiones | Cumplido en la ruta del tablero (search siempre con query) |

## Offline (context.setOffline + reload, tras la carga inicial)

- Service worker: 1 registro activo, cache versionada por el
  contenido del chunk servido: `hodei-boards-shell-b7864fe70995543d`
  en esta ejecucion (0173: el nombre deriva de la revision del chunk
  embebido; un rebuild con chunk distinto publica otro SW y la
  activacion borra las caches anteriores).
- Reload offline: `load` completa (shell cacheado), pero
  `bodyTextLength` 0 a los 2,5 s: el tablero paginado no pinta
  columnas sin API en esta entrega (la replica guarda detalles de
  tarea, no paginas del tablero). Declarado como limitacion: el
  arranque offline y la replica existen; la renderizacion offline
  del tablero queda NOT_RUN. Decision del corrector (0173), con la
  evidencia del data-layer real: `fetchBoardCards` sirve paginas de
  un contrato de recorrido del servidor (cursor, `totalVisible` y
  `snapshotRevision` propios, con reinicio por revision en el
  consumidor), y la replica solo guarda tareas vistas por las
  lecturas de lista/detalle, nunca paginas del tablero; servir una
  pagina local inventada corromperia ese recorrido y falsearia los
  totales de columna. Hacer el tablero offline exige paginas del
  tablero en la replica y una marca de stale en la UI de columnas.
- IndexedDB `hodei-boards-replica`: presente (`dbNames` la lista).
  En la ejecucion del corrector, 0 filas `task:` tras el clic
  forzado de la sonda (el detalle no llego a abrirse antes del corte
  de red); en la ejecucion original habia 1 fila (la tarea abierta
  por el clic). La durabilidad de la replica la fijan los tests bun
  sobre el store en memoria y esta sonda confirma el seam en el
  navegador (apertura de la base y conteo de filas).

## Correcciones del corrector (parche 0173, goldfish)

- SW: nombre de cache versionado por la revision del chunk servido
  (sustituido al servir en `web_assets.rs`, tambien en la exportacion
  estatica) y scripts/styles en red-primero con fallback a cache; un
  rebuild ya no puede servir JS viejo para siempre (test Rust).
- Flush al arrancar: `ApiClient` vacia la cola tambien al construirse
  (misma promesa unica en vuelo que el evento `online`); una cola
  `pending_remote` en una pestana ya online se vacia sin esperar un
  evento que nunca llega (test bun).
- Meta cableada: si la revision del tablero difiere de la guardada,
  las tareas de la replica se descartan (la cola sobrevive) antes de
  recordar la nueva revision; nunca se sirven como frescas offline
  (tests bun).
- Actor cableado: la particion usa el actor local vinculado de la
  app (`lib/local-actor`, el mismo seam del pie de actor de Studio,
  Mi trabajo y coordinacion), ligado al construir el cliente; sin
  actor guardado, la particion se declara `anonymous-local`
  (tests bun).
- Descarte con reversion: descartar con confirmacion revierte la
  copia optimista (vuelve a la base; un alta pierde su copia local;
  una entrada solo `prepared` no toca filas) en vez de dejar la
  edicion fantasma aplicada (tests bun).

## No ejecutado (NOT_RUN)

- Firefox, Safari y movil real (DoD#1): no hay arnes para ellos.
- INP: ver tabla.
- Division del bundle por rutas y presupuesto JS: ver tabla.
- Conflicto visible en UI: la retencion por campo existe en la
  replica/cola y en los tests de cliente; ninguna superficie visual
  nueva la muestra todavia.
- Tablero paginado offline desde la replica: ver Offline.
