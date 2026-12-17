# HDB-18 — Evidencia TUI de tareas/tablero (PAR-15)

Recibo reproducible: `compat/evidence/hdb-18/receipt.json`, generado por
`compat/runner/hdb18_receipt.py --candidate-bin <binario>`. El driver hace
`fork` de un PTY real con tamaño controlado, envía teclas/redimensiones/
señales y afirma sobre la salida renderizada y los ficheros de tarea
resultantes (AC7). Los pipes solo se usan en el diferencial no-TTY del
tablero Markdown, que es la superficie que el oráculo imprime en pipe.
Las transcripciones de pantalla limpia quedan en `transcripts/`.

## Cobertura por AC

| AC | Resultado | Evidencia |
| --- | --- | --- |
| AC1 recorridos con retorno de foco/selección | PASS (parcial declarado) | `list-detail-search`, `board-multi-move`, `editor-handoff`; tests `tui::tests` |
| AC2 orden/filtros/AC-DoD y mover varias | PASS | `board-multi-move` (2 tareas, resultados del core), `list-detail-search` (progreso AC 1/2) |
| AC3 teclado/vim/mouse, scroll/resize, anchos | PASS | `vertical-resize`, `emoji`, navegación en `list-detail-search`; mouse por código (click=selección, rueda=scroll) sin escenario PTY dedicado |
| AC4 editor externo | PASS | `editor-handoff` (cambio persistido y mensaje de recarga) |
| AC5 errores/señales/cierre | PASS | `signals` (SIGTERM y Ctrl-C restauran y no dejan procesos) |
| AC6 diferencias registradas | PASS | esta sección y `limitations` del recibo; sin réplica de snapshot declarada |
| AC7 PTY con teclado/tamaño/foco/cancelación | PASS | driver PTY de `hdb18_receipt.py` |

## Diferencias visuales y de interacción registradas (AC6)

No se declara réplica del snapshot visual. La TUI Rust es funcional sobre
los mismos contratos, con estas diferencias deliberadas o pendientes:

- Estilos por defecto de ratatui (sin colores por prioridad/estado ni
  temas de blessed); selección con vídeo inverso.
- Bordes rectos simples y cabecera/pie de una línea; el oráculo usa
  cajas blessed con más adorno y pie con atajos extendido.
- Tarjetas de tablero de dos líneas (ID+título, progreso+etiquetas); el
  oráculo distingue ítems ricos/planos y muestra más metadatos.
- Ayuda (`?`) como panel de texto completo; el oráculo usa un popup modal.
- Composer solo con título/estado/prioridad/tipo. Los campos del composer
  del oráculo (asignado, etiquetas, descripción, fecha, hito, dependencias,
  referencias, AC/DoD en el alta) quedan `NOT_RUN` en esta entrega.
- Mouse: clic para seleccionar y rueda para desplazar. El arrastrar entre
  columnas del oráculo queda `NOT_RUN`.
- `Shift+H` (ocultar columnas vacías) es un toggle de sesión; persistirlo
  en `config.yml` queda `NOT_RUN`.
- `board export --readme` y `--export-version` no están implementados; el
  export a fichero Markdown sí coincide en forma y contenido.

## Hallazgo sobre el oráculo (orden del export en pipe)

Con marcas de tiempo de igual segundo, el orden dentro de columna del
export Markdown del oráculo varía entre ejecuciones/directorios (carrera
de su carga asíncrona con un comparador que degrada a orden estable). El
candidato aplica de forma determinista el comparador declarado en
`src/board.ts` (fecha descendente, ID descendente) y el diferencial
compara la ruta de marcas separadas (>1 s) sobre el mismo proyecto.

## Técnica

- `ratatui 0.29` + `crossterm 0.28` desde la caché offline; parche
  vendorizado de `unicode-width` (0.2.3 publicado como 0.2.0 por el pin
  exacto de ratatui) y de `signal-hook 0.3.18` (ausente de la caché) en
  `vendor/`, para que `cargo build --offline` sea reproducible en limpio.
- Seam de terminal único (`TerminalGuard` + restauración compartida);
  señales SIGINT/SIGTERM vía `tokio::signal` en un hilo que marca un flag
  que el bucle sondea (Ctrl-C llega además como tecla en modo raw).
- Mutaciones reutilizadas sin cambios: `create_task`, `archive_task` y
  `move_tasks_to_status` (resultados parciales por tarea incluidos).
