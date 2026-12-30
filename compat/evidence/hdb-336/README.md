# HDB-336 — Claim de tarea en el payload de lista y candado en TaskCard (R9-04 follow-up)

**Veredictos separados**

| Alcance | Veredicto | Evidencia |
| --- | --- | --- |
| AC1 (API: lista con claim, cotejo con eligibility) | **PASS (perfil local/workspace, sin actor)** | Recibo `receipt.json` (checks `api_*`, campo `divergencias_ac1`) + `api-cotejo.json` |
| AC2 (candado en tablero y lista, solo vigente) | **PASS** | Recibo `receipt.json` (checks `tablero_*`/`lista_*`/`sin_*`/`alturas_*`) + capturas |
| AC3 (sin regresión de la superficie de colección HDB-311) | **PASS** en las focales de colección | `capability-traversal.txt` (9/9), `api-tasks-read.txt` (4/4) y re-ejecución HDB-311 en `hdb311-rerun/` (integridad PASS; conteos, movimientos y rechazo PASS) |
| Integridad del arnés 336 | **PASS** | `--self-test` PASS, `--verify` PASS, referencias del kit verificadas (138) |

El rótulo AC1 va acotado al perfil ejercitado (local/workspace, sin
actor) porque hay tres divergencias reales frente a eligibility,
declaradas en el recibo (`divergencias_ac1`) y ejercitadas abajo:

1. Con `?actor=<titular>`, eligibility puede decir `held-by-you`
   mientras la lista (sin actor) dice `held-by-other`; holder,
   generación y lease coinciden en ambos casos.
2. En perfil hosted la lista declara siempre `unknown` con nulls
   frente a eligibility, que resuelve por el servicio journal.
3. Ante un error de lectura del claim (registro corrupto),
   eligibility local devuelve 500 mientras la lista y la búsqueda
   degradan esa tarea a `unknown` con nulls, nunca a `free`.

La re-ejecución de HDB-311 mantiene su veredicto de producto previo
(FAIL solo por el caso tablero 1280×720, 1,075 %, bajo la excepción
AC5 ya aceptada en HDB-311): el candado no introduce regresión nueva
y su delta está descompuesto más abajo.

## Contrato nuevo del payload (aditivo)

`GET /api/tasks` y los valores de tarea de `GET /api/search` incluyen
por tarea, con los nombres y la semántica de
`GET /api/tasks/{id}/eligibility` (`eligibility_json`):

| Campo | Tipo | Semántica |
| --- | --- | --- |
| `claimState` | string | `free` \| `held-by-you` \| `held-by-other` \| `expired` \| `released` \| `quarantined` \| `unknown` |
| `claimHolderSubject` | string \| null | Titular de la reserva; `null` declarado cuando no hay registro o el proveedor no es consultable (nunca un holder vacío inventado) |
| `claimGeneration` | number \| null | Generación de la reserva; `null` sin registro |
| `leaseExpiresAtUnix` | number \| null | Vencimiento de la lease en segundos Unix; `null` sin registro |

- Sin registro: `claimState: "free"` con los otros tres en `null`.
- Registro expirado/liberado/en cuarentena: la generación y el
  titular se conservan y `claimState` lo declara (`expired`,
  `released`, `quarantined`); solo `held-by-you`/`held-by-other`
  son reserva vigente.
- Perfil alojado: la lista declara `unknown` con nulls (fail-closed,
  sin leer la tienda local ni filtrar titulares); el detalle por
  tarea sigue resolviendo por el servicio journal en eligibility.
- Fuente única local: `list_claim_summaries` (task_read) llama al
  mismo `explain_task` que el endpoint de eligibility, sobre el
  corpus visible, sin actor (la lista no lleva principal: una
  reserva viva lee `held-by-other`, igual que eligibility sin
  `?actor=`). Un fallo de lectura degrada esa tarea a `unknown`
  (ejercitado con un registro corrupto: ver más abajo),
  nunca a `free`.
- La búsqueda también lleva los campos porque el tablero web carga
  sus tarjetas desde `GET /api/search?includeReadiness=true`
  (`App.loadAllData` → `applySearchResults`), no desde la lista; es
  el mismo resumen y el mismo adjunto (`attach_task_claim`).
- Compatibilidad: campos aditivos en objetos que ya se servían.
  Verificado por consumidores: la web (lista y búsqueda, con el
  tipo `Task` extendido en el parche 0048), el SDK
  (`crates/hodei-boards/sdk/`, que consume el payload sin enumerar
  claves) y remote_cli (solo detalle, sin lista). CLI y MCP no
  replican el payload de lista: ya explican por `explain_task`.

## Frontend (parche 0048)

`0048-feat-web-candado-de-reserva-en-la-tarjeta-Studio-HDB-336.patch`
(serie 0001–0048, manifiesto `all_match: true`, 137 paquetes JS como
en HDB-315; CSS sin cambios):

- `TaskCard` (tile Studio compartido tablero/lista): el glifo
  `lock-keyhole` de Lucide del prototipo, con los trazados exactos,
  en la fila `.studio-board-tend` tras el icono de documentación —
  la posición del prototipo
  (`t.claim?.until > Date.now() ? icon('lock-keyhole') : ''`).
- Regla de pintado: solo con `claimState` `held-by-you` u
  `held-by-other` y generación presente (la misma vigencia que
  eligibility: expirada, liberada, en cuarentena, libre o
  desconocida no pintan). Nombre accesible:
  «Reservada por <titular> (generación <n>)» (`data-testid=
  "studio-claim-lock"`, `role="img"`).
- El `svg` desnudo toma el tamaño compartido de 17 px de la fila:
  cero efecto en altura (medido abajo). La tarjeta clásica queda
  intacta sin navegación Studio.
- `NOTICE.md` gana la sección «Candado de reserva en la tarjeta
  Studio (HDB-336 / R9-04)» con la tabla del manifiesto (JS
  7 565 117 bytes; +638 sobre HDB-315).

## Recorridos (navegador real contra el binario Rust)

Semilla R9 reconstruida por CLI (HOD-104 con claim importado por la
semilla: titular **Ada**, generación **1**), servidor en modo
workspace, Chromium/Playwright a 1440×900. Salida completa en
`runner-salida.txt`; cotejo persistido en `api-cotejo.json`.

| Comprobación | Resultado medido |
| --- | --- |
| Lista ↔ eligibility (HOD-104 reservada) | `held-by-other` / `Ada` / `1` / lease idénticos en ambos |
| Lista ↔ eligibility (HOD-101 libre) | `free` + tres `null` declarados en ambos |
| Search ↔ eligibility (HOD-104) | Los cuatro campos idénticos (fuente real del tablero) |
| Tablero con candado | Exactamente 1: en HOD-104 («Reservada por Ada (generación 1)»); 0 en las demás (`tablero-con-candado-1440.png`) |
| Lista con candado | Exactamente 1: en la fila HOD-104 (`lista-con-candado-1440.png`) |
| Expirada sin candado | Claim API de 1 s sobre HOD-102 → `expired` en lista y eligibility (mismo holder/generación); el tablero no pinta candado en HOD-102 y conserva el de HOD-104 (`tablero-expirada-1440.png`) |
| Liberada sin candado | Release API de HOD-104 (Ada, gen 1) → `released` en lista y en eligibility (cotejo tras el release en `api-cotejo.json`); 0 candados en tablero y lista (`tablero-sin-candado-1440.png`, `lista-sin-candado-1440.png`) |
| Registro corrupto (fail-closed ejercitado) | Claim API sobre HOD-103 y corrupción de `claim-hod-103.json` en la copia aislada: lista y search devuelven `unknown` con nulls (nunca `free`) y eligibility devuelve 500; tras restaurar el fichero (hash idéntico antes/después en el cotejo) la lista vuelve a `held-by-other` |
| Alturas | Tarjeta HOD-104 157,515625 px con y sin candado (Δ 0); fila 48→48; carriles 721,0625×3 Δ 0 |

## Sin regresión HDB-311 (AC3)

- `capability_traversal` (con el conteo de parches 47→48): **9/9 PASS**
  (`capability-traversal.txt`).
- `api_tasks_read`: **4/4 PASS**, incluido el test nuevo
  `task_list_claim_matches_eligibility_for_reserved_free_and_expired`
  (reservada, libre con nulls y expirada cotejadas lista↔eligibility
  y search↔lista) (`api-tasks-read.txt`).
- Re-ejecución completa de `hdb311_receipt.py` sobre el candidato
  (`hdb311-rerun/`, integridad PASS): conteos de la semilla correctos;
  recorridos de movimiento por teclado y ratón en tablero, por
  teclado en lista, rechazo con causa, cambio tablero↔lista, móvil
  sin recortes y fallback clásico en **PASS**; `edge_max_delta = 0,0`
  y `flat_max_delta = 0` en los seis casos (landmarks de tarjeta a
  Δ 0, sin cambio de alturas).
- Numérico por elemento (tablero, píxeles >32): la zona HOD-104 pasa
  de 967 a 1 000 px (+33) y la cascada HOD-105/106, las cabeceras y
  las píldoras de dependencias quedan idénticas; el porcentaje de
  región solo se mueve en tablero (1440: 0,820→0,824 %; 1280:
  1,070→1,075 %) y mejora en lista (1440: 0,508→0,506 %; 1280:
  0,654→0,651 %). Descomposición persistida en
  `zona-hod104-1440.json` (script `compat/runner/hdb336_zone_diff.py`,
  recomputable sobre los PNG del recibo 311, del rerun y del kit):
  entre el candidato antiguo y el nuevo hay 112 px distintos, todos
  en la banda de metadatos; por conjuntos, el glifo resuelve 33 px
  de diferencia contra el prototipo y añade 66 (fleco de
  antialiasing del trazo), neto +33; la caja del glifo coincide en
  x (clusters oscuros idénticos, 745–757 px, en prototipo y
  candidato nuevo; ausente en el antiguo). El resto de la zona
  sigue siendo la píldora «Revisión» ausente (dato de propuestas,
  R9-20) que ya dominaba los 967 px. La excepción AC5 de HDB-311
  queda acotada a los mismos grupos, sin controles recortados
  nuevos.
- `declared_tabs` sale FAIL en la re-ejecución por causa ajena y
  preexistente: el recorrido espera el aviso «Vistas … R9-05» de
  HDB-311, pero HDB-312 (posterior) entregó Vistas como superficie
  real (vistas por actor), así que el texto de estado ya no cambia
  al pulsarla. No se toca en esta tarea; queda anotado para el
  arnés de HDB-311.

## NOT_RUN honestos

- **Lector de pantalla real: NOT_RUN.** Sin lector en el entorno
  (el rerun 311 también deja `a11y_tree: NOT_RUN`). Quedan la
  evidencia de foco/teclado/ARIA de los recorridos y el nombre
  accesible del glifo verificado en el DOM.
- **Perfil alojado con servicio journal compuesto: NOT_RUN.** La
  lista alojada declara `unknown` (fail-closed); el cotejo con el
  journal de eligibility no se ejercitó. Sin servicio compuesto,
  eligibility ya responde `unknown` por la misma regla.
- **Exportación estática (snapshot publicado): NOT_RUN.** El
  snapshot se construye desde otros reads server-side y no lleva
  el resumen de claim; el candado no se pinta en ese modo.
- **Reserva en cuarentena en navegador: NOT_RUN.** La API la
  distingue (`quarantined`) y la regla de pintado solo admite
  `held-*`; no se construyó una operación irresoluble para
  fotografiarla.
- **Workspace completo y PipelineK: NOT_RUN** (solo focales, por
  disciplina de la tarea). Sin medición de coste en listas grandes:
  el resumen lee una vez por tarea seleccionada y la búsqueda una
  vez por tarea visible, el mismo orden que el adjunto de
  readiness existente.

## Riesgos

- El coste por petición crece linealmente con el número de tareas
  servidas (una lectura de claim por tarea, reutilizando el
  snapshot de authorities existente vía `explain_task`). Sin
  regresión medida en las focales; un corpus de miles de tareas
  haría el término cuadrático de readiness el dominante.
- En alojado, lista (`unknown`) y eligibility (journal) pueden
  divergir hasta cablear el servicio en la lectura de colección;
  está declarado en el contrato y nunca se inventa un estado libre.
- El veredicto visual de HDB-311 sigue FAIL solo por el caso
  1280×720 bajo su excepción AC5; el candado suma +33 px de fleco
  acotados al glifo, sin cambiar alturas ni landmarks.

## Reproducción

```sh
CARGO_BUILD_JOBS=2 cargo build --release --target x86_64-unknown-linux-gnu -j2 -p hodei-boards
python3 scripts/rebuild_web_bundle.py --oracle <checkout-oraculo> \
  --out-manifest crates/hodei-boards/assets/web/manifest.json   # verify: all_match
python3 compat/runner/hdb336_receipt.py --self-test
python3 compat/runner/hdb336_receipt.py --binary <binario> --kit <kit-R9-extraido>
python3 compat/runner/hdb336_receipt.py --verify compat/evidence/hdb-336/receipt.json
python3 compat/runner/hdb336_zone_diff.py --proto <kit>/referencia/pantallas/board-1440.png \
  --old compat/evidence/hdb-311/board-1440.png \
  --new compat/evidence/hdb-336/hdb311-rerun/board-1440.png \
  --receipt compat/evidence/hdb-336/hdb311-rerun/receipt.json \
  --out compat/evidence/hdb-336/zona-hod104-1440.json
python3 compat/runner/hdb311_receipt.py --binary <binario> --kit <kit-R9-extraido> \
  --out compat/evidence/hdb-336/hdb311-rerun
CARGO_BUILD_JOBS=2 cargo test -j2 -p hodei-boards --test capability_traversal --test api_tasks_read
```
