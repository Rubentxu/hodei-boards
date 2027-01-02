# Evidencia HDB-373 — replica local-first y presupuestos de arranque

Sonda real de navegador: `scripts/hdb373_browser_probe.mjs` sobre el
binario de este worktree (`browser --port <efimero> --host 127.0.0.1`),
corpus sintetico de 6 tareas, Chromium headless shell (Playwright
1.66.0-alpha-2026-11-18, revision de navegador 1260 cacheada).
Ficheros: `probe-desktop.json` (1440x900) y `probe-mobile.json`
(390x844 tactil). Son salidas literales de la sonda; el puerto es el
efimero asignado en la ejecucion.

## Medido (lectura honesta, corpus de 6 tareas en loopback)

| Presupuesto AC#3 | Escritorio | Movil emulado | Veredicto |
| --- | --- | --- | --- |
| JS inicial decodificado <= 2 MiB | 7.918.639 B | 7.918.639 B | NO CUMPLIDO (chunk unico estructural; dividir por rutas exige cambiar el build del oraculo y el supuesto de chunk unico del rebuild: fuera del alcance refinado) |
| LCP <= 2,5 s | 812 ms | 768 ms | Cumplido en este corpus minusculo y loopback; no extrapolable a 100.000 tareas |
| INP <= 200 ms | null | null | NOT_RUN: el headless shell no entrego entradas event-timing pese a clic real forzado sobre tarjeta |
| Sin `/api/tasks` ni `/api/search` pelados | 0 peticiones | 0 peticiones | Cumplido en la ruta del tablero (search siempre con query) |

## Offline (context.setOffline + reload, tras la carga inicial)

- Service worker: 1 registro activo, cache `hodei-boards-shell-v1`.
- Reload offline: `load` completa (shell cacheado), pero
  `bodyTextLength` 0 a los 2,5 s: el tablero paginado no pinta
  columnas sin API en esta entrega (la replica guarda detalles de
  tarea, no paginas del tablero). Declarado como limitacion: el
  arranque offline y la replica existen; la renderizacion offline
  del tablero queda NOT_RUN.
- IndexedDB `hodei-boards-replica`: presente, 1 fila `task:` (la
  tarea cuyo detalle se abrio con el clic de la sonda).

## No ejecutado (NOT_RUN)

- Firefox, Safari y movil real (DoD#1): no hay arnes para ellos.
- INP: ver tabla.
- Division del bundle por rutas y presupuesto JS: ver tabla.
- Conflicto visible en UI: la retencion por campo existe en la
  replica/cola y en los tests de cliente; ninguna superficie visual
  nueva la muestra todavia.
