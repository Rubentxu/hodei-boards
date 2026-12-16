# hodei-boards — steering del repo de producto

Este repo es el producto Hodei Boards. El steering del ecosistema y el
backlog único viven en el home repo `hodei-boards-home` (hermano en el
workspace): lee su `AGENTS.md` antes de tocar nada.

## Reglas de este repo

1. **Sin tracking paralelo.** Nada de ROADMAP operativo, CHANGELOG de
   progreso ni listas de tareas en Markdown aquí: toda tarea es `HDB-*` en
   el backlog del home repo, gestionada con la CLI `backlog` desde
   `hodei-boards-home/`.
2. **Workspace Cargo propio.** Los crates propios se llaman `hodei-boards-*`
   (`hodei-boards-core`, `hodei-boards-backlog`, `hodei-boards-store`,
   `hodei-boards`). Nada de dependencias `path` hacia repos hermanos: los
   contratos comunes se consumen por registro publicado.
3. **`hodei-boards-core` es puro:** sin SQL, HTTP, Git ni evaluadores de
   autorización. Los efectos viven en los adaptadores y en la composición.
4. **Sin push ni publicación sin autorización explícita** de la persona.
5. **Idioma:** identificadores y comentarios de código en inglés;
   documentación de producto en español con acentos; commits y PR en
   español sin acentos. Detalle completo en el `AGENTS.md` del home repo.

## Arranque

1. Desde `hodei-boards-home/`: `backlog instructions overview` y
   `backlog search "<tema>"`.
2. Lee este `README.md` para el estado real (bootstrap ≠ paridad).
