# Evidencia HDB-295 (KUBE-25): MCP remoto con autorizacion delegada

## Que se entrega

Endpoint MCP sobre Streamable HTTP en el servidor de equipo
(`serve-team`), en `POST /mcp/{account}/{project}`:

- Negociacion de protocolo en `initialize` (versiones soportadas
  `2025-06-18` y `2025-03-26`; una version de cliente no soportada
  recibe la mas reciente), sesion con `Mcp-Session-Id`, `tools/list`,
  `tools/call`, `ping`, `notifications/initialized`,
  `notifications/cancelled` (202, con recibo correlacionado por
  request id) y terminacion de sesion con `DELETE`. Un `GET` sobre
  el endpoint responde 405: este servidor no ofrece stream SSE
  iniciado por el servidor (limite declarado; el contrato lo permite).
- La ejecucion de herramientas NO se duplica: `tools/call` delega
  en el nucleo hosted existente (`interfaces::mcp::call_hosted_tool`)
  sobre el mismo `HostedQueryService`, el mismo evaluador Cedar y
  el mismo `DigestAuthenticator` del servidor de equipo. El MCP
  stdio local no se toca.
- Autorizacion delegada efectiva en cada peticion: mismo esquema
  bearer por digests del servidor de equipo; validacion de
  `Origin`/`Host` contra la politica declarada (loopback, host
  publico configurado y `--mcp-allowed-origin` repetible); audiencia
  esperada del recurso (`--mcp-audience`, por defecto el HRN del
  proyecto servido) contra la audiencia declarada en la fila de
  identidad (columna 5 opcional); alcance por proyecto (columna 6
  opcional de la fila: lista separada por comas o `*`; sin columnas
  extra se conserva el comportamiento legado sin restriccion de
  audiencia/proyecto); sesion ligada a la credencial (digest,
  sujeto, cuenta y proyecto): una sesion ajena se rechaza siempre;
  revocacion en caliente con `POST /admin/revoke` en el listener
  admin (credencial admin, cuerpo solo con el sujeto): el siguiente
  uso del token revocado falla cerrado en todas las superficies,
  sin reiniciar el servidor.
- Cada decision del endpoint deja un recibo correlacionado (sesion,
  request id JSON-RPC, metodo, resultado) en el log en memoria del
  endpoint y en el sink de auditoria compartido del proceso
  (`operationKey` = `mcp-remote:<sessionId>:<requestId>`).

## Comando reproducible (sin secretos)

```sh
CARGO_BUILD_JOBS=2 cargo build -p hodei-boards -j2 --bin hodei-boards
python3 compat/evidence/hdb-295/run_external_exercise.py \
  --binary target/debug/hodei-boards
```

El script levanta el `serve-team` real sobre TLS con un fixture
efimero (copia de `compat/fixtures/hdb16-populated`), certificado
autofirmado efimero y tokens sinteticos (al servidor solo llegan
sus digests SHA-256), y escribe `receipt.json` junto a este README.

## Cliente externo usado (declarado)

Un cliente HTTP sintetico propio en Python (`http.client` sobre
TLS, en `run_external_exercise.py`): habla directamente el
transporte Streamable HTTP. No es un cliente MCP oficial; no habia
uno disponible en el host para este ejercicio.

## Resultado

`receipt.json`: veredicto PASS, 20/20 comprobaciones — dos clientes
(alice y eve) completan initialize negociado, `tools/list`,
`tools/call` (`get_task`, `counts`) y cancelacion (`requestId 99`)
con ids correlacionados en la auditoria del servidor; negativos:
sesion ajena 403, audiencia de otro recurso 403, proyecto fuera de
alcance 403, origen no admitido 403, token revocado en caliente
401; tras cada negativo el cliente bueno sigue operativo.

Suite focal asociada (misma entrega): `tests/mcp_remote.rs`
(3 tests) y las suites `mcp_stdio`, `mcp_client_config`,
`team_server` y `remote_cli` en verde sin cambios de comportamiento.

## Limites declarados

- Sin stream SSE `GET` del endpoint (405); las respuestas `POST`
  son JSON (validas en el contrato Streamable HTTP).
- Cuerpos por lotes (array JSON-RPC) rechazados: un objeto por POST.
- Las columnas 5/6 del fichero de identidades son opcionales: una
  fila legada de 4 columnas no declara audiencia ni alcance y se
  comporta como antes en todas las superficies.
- Revocacion y sesiones en memoria del proceso (un proceso, como el
  registro del servidor de equipo): reiniciar el proceso limpia
  ambas; la revocacion operativa entre reinicios queda fuera.
