# Hodei Boards

Boards es el producto de Hodei que conserva la intención de trabajo:
tareas, criterios, dependencias, decisiones de aceptación y vistas, para
que personas y agentes trabajen sobre la misma información desde la UI, la
CLI o MCP. Hodei es la marca y la plataforma; Boards es este producto.

El objetivo es un port en Rust compatible con el comportamiento
comprometido de Backlog.md, integrado con los contratos reales de Hodei
(HRN, Authz): abrir una tarea, comprender qué se pide, ver qué impide
avanzar, conocer quién actúa y con qué autoridad, revisar el resultado y
continuar desde el último hecho confirmado.

## Estado

**Bootstrap (2026-12-16).** El workspace Cargo compila y el binario
responde `--help`/`--version`. No hay paridad con Backlog.md ni capacidad
de producto implementada todavía: eso es el programa de trabajo del backlog
`HDB-*`. No afirmes compatibilidad por la sola presencia de los crates.

## Estructura

| Pieza | Responsabilidad |
| --- | --- |
| `hodei-boards-core` | Modelo de trabajo, identidad y reglas puras, sin SQL, HTTP ni Cedar |
| `hodei-boards-backlog` | Formato compatible y adaptación de Git/Markdown |
| `hodei-boards-store` | Proyecciones y estado operacional durable |
| `hodei-boards` | Composición, casos de uso, CLI/MCP/HTTP y conectores |

Cada repo conserva su propio historial y su propio `Cargo.toml`: no hay
dependencias `path` entre repos hermanos; los contratos comunes
(`hodei-hrn`, `hodei-authz`, …) se consumen por registro publicado.

## Compilación

```bash
cargo build --release
./target/release/hodei-boards --help
./target/release/hodei-boards --version
```

## Planificación

El backlog único vive en el home repo
[`Rubentxu/hodei-boards-home`](https://github.com/Rubentxu/hodei-boards-home)
(identificadores `HDB-*`), gestionado con la CLI `backlog` desde ese
directorio. Este repo no contiene tracking paralelo: sin ROADMAP operativo
ni listas de tareas propias. La propuesta de producto importada al backlog
procede del paquete `hodei-boards-propuesta-final-2026-12-16.zip`
(conservado en la raíz del workspace como procedencia).

## Licencia

MIT — véase [`LICENSE`](LICENSE). El upstream Backlog.md también es MIT;
sus avisos se conservan con cualquier código que se porte.
