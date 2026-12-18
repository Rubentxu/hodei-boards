# HDB-25 — Evidencia de exportaciones (PAR-18)

Recibo reproducible: `compat/evidence/hdb-25/receipt.json`, generado por
`compat/runner/hdb25_receipt.py --candidate-bin <binario>`. El driver
ejecuta el oráculo fijado (1.57.4) y el candidato sobre copias
independientes de `compat/fixtures/hdb25-export/` (proyecto generado con
el propio oráculo: tareas ricas con subtareas/asignados/etiquetas/
dependencias a archivada/preguntas/comentarios, tarea con estado Draft
en `tasks/`, tarea con estado en blanco, borrador, documento gestionado
con adjuntos y documento Markdown sin gestionar, decisión activa y
archivada, milestone activo con due date y archivado, y configuración
con `decision_statuses`, tipos, prioridades, proyectos, `definition_of_done`,
`hide_empty_columns` y `zero_padded_ids`). Los casos de cliente conducen
el sitio exportado en Chromium headless (Playwright) servido por un
hilo HTTP local del propio driver y desde `file://`, sin el servidor
del producto.

## Inventario del contrato (sondeado contra el oráculo)

| Superficie | Variantes del oráculo |
| --- | --- |
| `board export [filename] [--force] [--readme] [--export-version <v>]` | fichero (defecto `Backlog.md`) con prompt de sobreescritura; README con marcadores `BOARD_START/BOARD_END`, inserción antes de `## License` o append; bloqueo por duplicados; carga cross-branch con líneas de progreso |
| `browser export <directory> [--tasks\|--docs\|--decisions\|--milestones]` | sin flags = las cuatro colecciones; snapshot JSON embebido con subconjunto de config publicado; assets del bundle + adjuntos `assets/` referenciados desde el Markdown, con manifiesto y poda |

## Cobertura por AC

| AC | Resultado | Evidencia |
| --- | --- | --- |
| AC1 variantes de board export sin tocar texto ajeno | PASS | B1–B18, B19–B22: bytes del fichero y del README (marcadores, License, append, creación, subdirectorio), prompt pipe n/vacío/y/EOF, `--force`, errores Commander, bloqueo por duplicados, cross-branch |
| AC2 sitio estático con exactamente las entidades/selecciones | PASS | R1–R6 (snapshot semántico y shell por bytes), R7–R10/R14 (destino protegido, poda, anidado, exclusión cross-branch), C1–C3 (navegación real) |
| AC3 escritura deshabilitada sin API ficticia | PASS | C1/C2/C3: sin botones de escritura visibles y 0 peticiones `/api/` ni externas en navegador real |
| AC4 sin red ni servidor, rutas base y temas heredados | PASS | C1 por HTTP local y C2 `file://` (paridad con el oráculo; ver limitaciones); el bundle es el cliente heredado byte a byte |
| AC5 comparación semántica y por bytes con diferencias declaradas | PASS | este recibo: fichero/README/assets byte a byte salvo timestamp y versión declarados; snapshot comparado semánticamente y la shell byte a byte tras sustituir la versión |
| AC6 alcance workspace | PASS | W1 (raíz sin selección rechaza; con `--workspace-project` exporta dentro del proyecto), R11 (`--file` rechaza en ambas posiciones), R13/B19 (bloqueos) |

## Qué venía de HDB-18/HDB-26 y qué es nuevo

- Reutilizado de HDB-18: el export Markdown del pipe (`render_board_markdown`),
  las reglas de marcadores/`## License` de `src/readme.ts` y el comparador
  declarado de columna. Las celdas se completan ahora con el formato del
  snapshot (ID en mayúsculas, asignados `@`, etiquetas `#`, prefijo de
  subtarea y anidado bajo el padre con el mismo estado).
- Reutilizado de HDB-16/HDB-20: el bundle del cliente embebido
  (`assets/web/`) y los serializadores JSON de la API local, ahora con
  variantes de snapshot (`snapshot_*_json`).
- Reutilizado de HDB-13/HDB-23: la resolución cross-branch
  (`build_branch_index`/`merge_working_copy`) y la selección de proyecto
  workspace (`--workspace-project` fija `BACKLOG_CWD`).
- Nuevo en HDB-25: prompt de sobreescritura con semántica pipe del
  snapshot, bloqueo por duplicados en ambos exports, carga cross-branch
  del board export con sus líneas de progreso, y el comando completo
  `browser export` (snapshot, transformación de la shell, copia/poda de
  adjuntos con manifiesto, lock de destino y guardas de symlink).

## Limitaciones declaradas

Las diferencias de entorno y de comportamiento aceptadas quedan
registradas en `declared_differences` del recibo. Las principales:

- Marcas `Generated on:` y etiquetas de versión propias de cada CLI
  (comparaciones byte a byte con sustitución declarada).
- El volcado de código fuente de Bun en los stderr de error del
  oráculo no se reproduce; se comparan código de salida y mensaje.
- La pantalla de carga TTY del oráculo no se reproduce; el prompt se
  compara por pipe (determinista) y con un caso PTY funcional del
  candidato (B22).
- `file://` en Chromium sin flags está bloqueado por la política de
  módulos ES para el export del oráculo y para el del candidato por
  igual (paridad en C2); servido por HTTP local funciona siempre y
  desde disco funciona cuando el navegador permite la carga local de
  módulos.
- El descubrimiento de adjuntos usa extracción por líneas (inline,
  referencias y atajos, sin bloques cercados) en lugar del AST Markdown
  completo; los spans de código inline no se excluyen.
- La línea de progreso cross-branch para mezclas con ramas remotas
  sigue la redacción observada para ramas locales.

## Reproducir

```bash
cargo build --offline --release --bin hodei-boards
python3 compat/runner/hdb25_receipt.py --candidate-bin <ruta-al-binario-release>
```
