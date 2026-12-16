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
   contratos comunes se consumen por registro publicado con versiones
   exactas (`hodei-hrn = "=0.2.1"` en core; `hodei-authz = "=0.1.2"` y
   `hodei-authz-axum = "=0.2.1"` en la composición).
3. **`hodei-boards-core` es puro:** sin SQL, HTTP, Git ni evaluadores de
   autorización. Los efectos viven en los adaptadores y en la composición.
4. **Identidad de build honesta.** `build.rs` embebe revisión Git corta
   (con sufijo `-dirty` si el árbol tiene cambios sin commitear) y perfil
   de Cargo; sin Git utilizable se reporta `unknown`. `--version` y
   `--help` muestran `hodei-boards <versión> (revision <sha>[-dirty],
   profile <perfil>)`; la lógica de formato y fallback sin Git se prueba en
   `crates/hodei-boards/src/build_identity.rs` y los tests de contrato
   viven en `crates/hodei-boards/tests/`.
5. **Herramienta de porting aislada.** `rust-anything` está fijada en
   `compat/locks/rust-anything.lock`; su checkout vive en `lab/` de la
   raíz del workspace, no se instala globalmente ni se añade como
   dependencia del producto, y su MSRV no se impone a este workspace.
6. **Sin push ni publicación sin autorización explícita** de la persona.
7. **Idioma:** identificadores y comentarios de código en inglés;
   documentación de producto en español con acentos; commits y PR en
   español sin acentos. Detalle completo en el `AGENTS.md` del home repo.

## Arranque

1. Desde `hodei-boards-home/`: `backlog instructions overview` y
   `backlog search "<tema>"`.
2. Lee este `README.md` para el estado real (bootstrap ≠ paridad).
