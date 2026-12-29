# Evidencia HDB-290 (KUBE-07): agente local por MCP stdio

## Qué se entrega

El servidor MCP stdio ya existía (`mcp start [--cwd <path>]
[--workspace-file <path>] [--workspace-project <key>] [--debug]`,
con stdout reservado al protocolo JSON-RPC). Esta tarea añade el
generador de configuración por cliente que faltaba:

`hodei-boards mcp config [--client <kind>] [--name <name>]
[--binary <path>] [--cwd <path> | --workspace-file <path>
[--workspace-project <key>]] [--output <path>]`

- Emite un único documento JSON por stdout (o lo escribe en
  `--output`, dejando stdout vacío) con la ruta **absoluta**
  canonizada del binario instalado (este ejecutable por defecto,
  o `--binary` resuelto y canonizado) y el proyecto o workspace
  **explícito**: argumentos `mcp start --cwd <raíz>` o
  `--workspace-file <manifiesto> [--workspace-project <clave>]`,
  campo `cwd` del proceso y una única variable de ambientación
  fijadora (`BACKLOG_CWD` o `HODEI_BOARDS_WORKSPACE_FILE`).
  Sin shell y sin rutas relativas ambiguas: un subdirectorio del
  proyecto resuelve a su raíz exacta.
- Dialectos: genérico/Claude/Cursor (`mcpServers`) y VS Code
  (`servers` con `"type": "stdio"`).
- Privilegio mínimo: el proceso generado se lanza directamente
  (sin shell), con el `cwd` correcto y solo la variable fijadora
  en `env`; nunca secretos. Borrar el fichero de configuración
  generado no borra ningún dato del proyecto (el generador solo
  lee; los proyectos nunca viven dentro de la configuración).
- Rechazos claros antes de emitir nada (exit 1, motivo en stderr,
  stdout vacío): `--cwd` inexistente, directorio sin proyecto,
  binario inexistente o no ejecutable, `--workspace-project` sin
  `--workspace-file` explícito, ambos destinos a la vez, clave de
  workspace desconocida y manifiesto inválido. El servidor, por su
  parte, ya rechazaba un `--cwd` inexistente sin emitir frames.

## Comando reproducible (sin secretos)

```sh
CARGO_BUILD_JOBS=2 cargo test -p hodei-boards -j2 --test mcp_client_config -- --test-threads=2
CARGO_BUILD_JOBS=2 cargo test -p hodei-boards -j2 --test mcp_stdio -- --test-threads=2
python3 compat/evidence/hdb-290/run_two_client_exercise.py
```

El ejercicio construye solo el paquete del binario en serie
(`CARGO_BUILD_JOBS=2`, `-j2`), genera la configuración de A
(cliente claude) y de B (cliente vscode) con `--output`, lanza
**dos clientes MCP stdio independientes desde esas configuraciones**
contra dos proyectos homónimos (mismo `project_name` «Same Name»,
misma tarea `TASK-1`, centinelas distintos) y comprueba aislamiento,
negativos, cancelación y borrado de configuración. Recibo en
`receipt.json` de esta carpeta (comandos exactos incluidos).

## Resultados (recibo `receipt.json`)

18/18 checks PASS. AC1 PASS, AC2 PASS.

| Check | AC | Resultado |
| --- | --- | --- |
| gen_config_a_file_written, gen_config_a_absolute_pinned | AC1 | PASS (ruta absoluta, args fijan `--cwd`, env solo `BACKLOG_CWD`) |
| gen_config_b_vscode_type_stdio, gen_config_b_absolute_pinned | AC1 | PASS (wrapper `servers`, `type: stdio`) |
| client_a_initialize, client_b_initialize | AC1 | PASS (`protocolVersion 2025-06-18`, `backlog.md 1.57.4`) |
| tools_list_both_clients | AC1 | PASS (48 herramientas en cada cliente) |
| client_a_lists_and_rereads_own_task / client_b_… | AC1 | PASS (cada uno lista y relee solo su centinela) |
| stdout_protocol_only_both | AC1 | PASS (toda línea stdout es un frame JSON-RPC 2.0) |
| homonym_isolation | AC2 | PASS (sin fugas entre homónimos) |
| nonexistent_cwd_generator_rejected / _server_rejected | AC2 | PASS (`rc=1`, stdout vacío, motivo en stderr) |
| other_project_untouched_after_negatives | AC2 | PASS (B sigue sirviendo tras los rechazos) |
| client_a_survives_own_cancellation | AC2 | PASS (A responde tras `notifications/cancelled`) |
| cancel_and_close_a_leave_b_working | AC2 | PASS (cerrar A no tumba a B) |
| delete_config_preserves_project_data | AC2 | PASS (hashes del proyecto idénticos tras borrar la config) |
| project_still_serves_after_config_deletion | AC2 | PASS (nuevo proceso lee la tarea de B) |

Suite Rust durable asociada (`mcp_client_config`, 7 tests PASS):
forma absoluta/mínima de la configuración, dos clientes homónimos
simultáneos con initialize+list+relectura, cancelación/cierre sin
afectar al otro, destinos inválidos, borrado de configuración,
destinos workspace fijados y lanzables (`--workspace-file` solo y
con `--workspace-project`), y `--debug` escribiendo en stderr,
nunca en stdout. Suites previas tocadas: `mcp_stdio` 23 PASS,
`completions` 7 PASS, `cli` 11 PASS.

Versiones del ejercicio: binario `hodei-boards 0.1.0` (revisión
del árbol en el momento de la corrida, ver `receipt.json`),
`rustc 1.99.0`, Python 3.15.3; host Linux x86_64 con
`MemAvailable` muy por encima del umbral de 20 GiB (registrado en
el recibo). Sin secretos en ningún paso.

## NOT_RUN y límites honestos

- Clientes MCP reales de terceros (Claude Code/Desktop, Cursor,
  VS Code): **NOT_RUN**. El ejercicio y la suite usan un cliente
  JSON-RPC stdio sintético propio, declarado como tal en el
  código y en el recibo (`thirdPartyClientsDetected`: `claude` y
  `code` existen en este host, `cursor` no; ninguno se ejercitó
  como cliente MCP real). La configuración emitida sigue los
  esquemas públicos documentados de esos clientes, pero el
  handshake real cliente→servidor de cada producto queda fuera.
- Windows y macOS: sin host. La única dependencia de plataforma
  es el bit ejecutable Unix al validar `--binary`.
- El modo workspace completo (herramientas `workspace_*`) no se
  ejercita en este ejercicio de dos proyectos; el generador fija
  `--workspace-file`/`--workspace-project` y esa fijación sí está
  cubierta por la suite Rust (generación y arranque reales).
- Fijación por roots del cliente: un servidor lanzado sin
  `--cwd` sigue pudiendo descubrir proyecto por roots (comportamiento
  previo); las configuraciones generadas siempre fijan el destino
  explícito, que es lo que pide la tarea.

## Reversión

```sh
git revert --no-edit <commit-evidencia> <commit-implementacion>
```

Vuelve `mcp` a conocer solo `start`, retira el generador
`mcp/config.rs`, la suite `mcp_client_config.rs`, los completados
de `config` y esta evidencia. Los ficheros de configuración ya
generados en máquinas de usuario quedan huérfanos pero inertes
(apuntan a `mcp start --cwd …`, que sigue existiendo); retirar una
configuración es borrar su fichero JSON, sin tocar datos.
