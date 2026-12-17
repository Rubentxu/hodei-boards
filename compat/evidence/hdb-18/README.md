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
| AC1 recorridos con retorno de foco/selección | PASS | `list-detail-search`, `board-multi-move`, `editor-handoff`, `composer-extra-fields` (alta con descripción y fecha con la misma secuencia en ambos; Enter avanza sin crear y `Shift+H` persiste en `config.yml`); tests `tui::tests` |
| AC2 orden/filtros/AC-DoD y mover varias | PASS | `board-multi-move` (2 tareas, resultados del core), `list-detail-search` (progreso AC 1/2) |
| AC3 teclado/vim/mouse, scroll/resize, anchos | PASS | `vertical-resize`, `emoji`, navegación en `list-detail-search`, `mouse-pty` (clic y rueda SGR con foco observable; arrastre sin efecto en ambos, ver diferencias) |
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
- Composer: el alta del oráculo (`FIELD_ORDER` en `task-composer.ts`) solo
  expone título, descripción, fecha, estado, tipo, prioridad y proyecto
  (con proyectos configurados). Asignado, etiquetas, dependencias, hito,
  referencias y AC/DoD no existen en el alta del oráculo (sonda PTY y
  fuente), así que no son campos a replicar. El candidato cubre los siete
  con el mismo efecto al crear: el escenario `composer-extra-fields`
  ejecuta el alta en ambos con la misma secuencia y los ficheros creados
  por el recorrido canónico coinciden, salvo la marca de creación
  (`created_date`). En ese recorrido canónico la navegación coincide:
  Enter avanza de campo como Tab (desde el título no crea) y solo crea
  desde el botón «Create task» (Tab×4 desde la fecha); el pie y el panel
  del composer («Enter on Create creates») lo reflejan. Limitación P3
  (borde de Tab): más allá del botón «Create task», Tab/Down en el
  candidato se sujeta en el botón (clamp), mientras el oráculo sigue
  ciclando por los campos; esta diferencia de sobrepaso no afecta al
  recorrido canónico ni a los ficheros creados por él.
- Mouse: clic para seleccionar y rueda para desplazar, con evidencia PTY
  (`mouse-pty`). El arrastre entre columnas no mueve tareas en ninguno de
  los dos programas: la sonda PTY sobre el tablero del oráculo con
  secuencias SGR de clic/rueda/arrastre (barrido de filas, prensa-mueve-
  suelta entre columnas) no produjo salida ni cambio de estado, y
  `src/ui/board.ts` no registra handlers de ratón (solo `mouse: true` de
  pantalla); el mecanismo compartido de movimiento es el modo teclado.
  El candidato se mantiene en ese mismo nivel sin arrastre.
- `Shift+H` (ocultar columnas vacías) persiste `hide_empty_columns` en
  `config.yml` al instante mediante `save_config` (serializador que
  conserva el resto del fichero), igual que el oráculo; el escenario
  `composer-extra-fields` lo verifica en ambos (true y false al alternar,
  con el resto de la configuración intacto).
- `board export --readme/--export-version` están implementados sobre el
  export Markdown compartido (reglas de marcadores/`## License`/append de
  `src/readme.ts`, con su caso diferencial en `board-pipe-differential`).
  La etiqueta de versión por defecto es la de cada CLI (oráculo 1.57.4,
  candidato su versión de paquete); el diferencial fija
  `--export-version 9.9` para comparar el resto de la salida.

## Hallazgo sobre el oráculo (orden del export en pipe)

Con marcas de tiempo de igual segundo, el orden dentro de columna del
export Markdown del oráculo varía entre ejecuciones/directorios (carrera
de su carga asíncrona con un comparador que degrada a orden estable). El
candidato aplica de forma determinista el comparador declarado en
`src/board.ts` (fecha descendente, ID descendente) y el diferencial
compara la ruta de marcas separadas (>1 s) sobre el mismo proyecto.

## Técnica

- `ratatui 0.29` + `crossterm 0.28` desde la caché offline; único parche
  vendorizado: `unicode-width` (0.2.3 publicado como 0.2.0 por el pin
  exacto `=0.2.0` de ratatui 0.29.0, ausente de la caché) en
  `vendor/unicode-width`, para que `cargo build --offline` sea
  reproducible en limpio. `signal-hook 0.3.18` se resuelve del
  registro/caché offline sin parche (copia vendor retirada al comprobar
  un build offline limpio sin ella).
- Seam de terminal único (`TerminalGuard` + restauración compartida);
  señales SIGINT/SIGTERM vía `tokio::signal` en un hilo que marca un flag
  que el bucle sondea (Ctrl-C llega además como tecla en modo raw).
- Mutaciones reutilizadas sin cambios: `create_task`, `archive_task` y
  `move_tasks_to_status` (resultados parciales por tarea incluidos).
