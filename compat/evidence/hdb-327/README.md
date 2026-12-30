# HDB-327 — R9-18 Catálogo visible y API local (evidencia)

Página **Agentes** del marco Studio sobre la copia `workspace`
de laboratorio, servida por el binario Rust, con su pestaña
**Catálogo** conectada al catálogo real de `capabilities.rs` y
el drawer de **API local** con los extremos y límites reales.
Sin tienda paralela ni constante de conteo: la lista declarada
sale del `GET /api/capabilities/discover` local sin filtrar, el
conjunto disponible del mismo extremo bajo el perfil elegido
(local completo o local de solo lectura) y la superficie
(todas, CLI, MCP o WebMCP), y el contrato de la operación
seleccionada del `GET /api/capabilities/describe` (parches web
`0128`–`0132`; bundle `all_match: true`, 132 parches). La
ejecución de operaciones desde la consola JSON es R9-19: esa
pestaña queda declarada y ningún detalle ofrece ejecución.

## Superficie entregada

- **Pestañas de Agentes**: Coordinación (HDB-324, intacta),
  Catálogo · N (N servido por discover, nunca una constante;
  hoy 52 en local completo): ese N es el total declarado sin
  filtrar por contexto —también 52 en solo lectura, donde los
  disponibles son 22—, así que el nombre accesible y el título
  de la pestaña declaran ambos números («N declaradas en total,
  M disponibles en este perfil», con los valores servidos de
  cada contexto) junto al conteo del cuerpo, que sí es el de
  disponibles del contexto; una línea visible adicional junto
  a la pestaña o al conteo ensancharía los rects `tab_catalog`
  y `count`, que están en el scope de bordes, y rompería esa
  medida, por lo que la aclaración visible vive aquí y la de
  interacción en el nombre accesible/título (parche `0132`).
  Y Consola JSON (declarada R9-19).
  El botón API local abre el drawer lateral sobre la pestaña
  activa; al abrirlo el foco cae en su botón de cierre, Tab y
  Shift+Tab ciclan dentro del drawer (trampa de foco acorde
  con su `aria-modal="true"`, asertada por DOM: Tab desde el
  último control vuelve al primero) y al cerrarlo (Escape o
  fondo) vuelve al botón API local.
- **Catálogo**: buscador por acción o alias (id, título,
  descripción, permiso, efecto y aliases servidos), selector
  de superficie («Todas las interfaces», CLI, MCP, WebMCP) y
  selector de perfil (Local completo / Local · Solo lectura)
  en la fila de pestañas; conteo visible «N capacidades» =
  disponibles del contexto elegido, con «M no disponibles»
  aparte cuando el contexto restringe. Cada fila muestra el id
  servido, el título servido y los distintivos de superficie
  de sus handles reales; las no disponibles en el contexto
  llevan el distintivo «No disponible», no se ocultan ni se
  ofrecen como activas.
- **Operación seleccionada**: contrato real desde `describe`
  en el mismo contexto —resultado, descripción, campos
  obligatorios (`input.required`), resto de campos,
  condicionales si los hay, permiso, efecto, versión,
  idempotencia, sin conexión, aliases CLI/MCP/WebMCP, ayuda
  CLI— más el veredicto de disponibilidad servido
  (`available (ok, HTTP 200)`, `denied (permission-denied,
  HTTP 403)`, `absent (not-on-surface, HTTP 404)`…). Sin
  botón de acción en ningún veredicto.
- **No disponible con motivo y alternativa**: el detalle
  muestra el motivo servido («El servidor responde denegado
  (permission-denied, HTTP 403): … requiere (write)») y la
  alternativa honesta («Cambia el perfil a «Local completo»…»
  o las superficies donde la operación sí está declarada).
  El texto se construye solo desde `status`, `reason` y el
  registro servido.
- **Drawer de API local**: perfil servido, versión y conteo
  del catálogo en el contexto actual, extremos reales
  (`discover` con `permission`/`surface`, `describe?id=`) y
  los límites del contrato (parámetros válidos y su 400,
  versión no soportada con lista vacía y
  `versionStatus unsupported`, veredictos 200/403/404 de
  `describe` con `status`/`reason` en el cuerpo, perfil local
  siempre en este servidor —el hospedado lista 0 por CLI— y
  las áreas sin catalogar `work`, `plan`, `execution`,
  `fabric`).
- Con el marco Studio apagado se renderiza la vista declarada
  (`StudioDeclaredView` agents/R9-18), sin raíz Studio.

## Tabla visual (Visual.csv R9-18, 6 filas)

Regiones entregadas: recorte de contenido `x=[234,W)` escritorio /
`x=[0,W)` móvil, `y=[0,H)`. Veredicto de integridad del arnés:
**PASS**; veredicto de producto: **FAIL** solo por el exceso
numérico de las seis filas, descompuesto por elemento en
`element_slices` y acotado en las excepciones del recibo. Bordes:
**PASS en el scope de claves del recibo** en las seis filas
(≤4 px escritorio, ≤6 px móvil; bordes 0,0 px en escritorio y
1,45 px en catalogo-390; fuera de ese scope quedan el alcance,
la nota y la caja en catálogo y el título y el `pre` del panel
en api, medidos en slices) y colores planos cumplen (planos
con delta 0). El suelo del kit medido sin
candidato supera el 1 % en catalogo-1280 (1,189 %),
catalogo-390 (2,649 %) y api-390 (2,145 %); queda bajo
presupuesto en las otras tres (0,77 % / 0,693 % / 0,949 %).

| Caso | % >32 RGB | Sobre el 1 % | Borde máx. | Plano máx. | Veredicto |
| --- | --- | --- | --- | --- | --- |
| catalogo 1440×900 | 1,926 % | +10056 px | 0,0 / 4 px | 0 | DIFERENCIA |
| api 1440×900 | 5,673 % | +50720 px | 0,0 / 4 px | 0 | DIFERENCIA |
| catalogo 1280×720 | 2,327 % | +9991 px | 0,0 / 4 px | 0 | DIFERENCIA |
| api 1280×720 | 8,057 % | +53147 px | 0,0 / 4 px | 0 | DIFERENCIA |
| catalogo 390×844 | 5,66 % | +15340 px | 1,45 / 6 px | 0 | DIFERENCIA |
| api 390×844 | 16,178 % | +49962 px | 0,0 / 6 px | 0 | DIFERENCIA |

El FAIL se mantiene en las seis filas y ninguna excepción lo
convierte en PASS. La causa es dato, no presentación: en
catalogo, los títulos servidos en inglés y los distintivos de
handles reales (46 de 52 filas difieren en canales frente a
SDK/API del prototipo) viven en los slices fila/caja/nota; en
api, el cuerpo entero del drawer es el contrato real servido
frente a la demo `window.hodeiStudio` del prototipo (que
declara estar separada de producción), descompuesto en
titulo_panel/codigo_panel/panel/fondo. Sin controles ausentes
ni recortados dentro de la región en las seis filas
(inventario por caso en el recibo; `catalog_box` fuera de la
región en 1280/390 es contenido bajo el fold, no un recorte).

Descomposición del suelo (excepción 4 del recibo): el suelo sin
candidato es 0,770 % en catalogo-1440, 0,693 % en api-1440,
1,189 % en catalogo-1280, 0,949 % en api-1280, 2,649 % en
catalogo-390 y 2,145 % en api-390. El solape suelo∩candidato
dentro de la región entregada (umbral >32 RGB) es 7.344 px en
catalogo-1440, 5.256 px en api-1440, 7.530 px en
catalogo-1280, 4.964 px en api-1280, 6.119 px en catalogo-390
(32,8 % de sus 18.631 px sobre el umbral) y 4.902 px en
api-390 (9,2 % de sus 53.253 px sobre el umbral). Quedan
píxeles propios del candidato en todas las filas por encima
del presupuesto: 12.512 px en catalogo-390 (3,8× el
presupuesto del 1 % de esa fila) y ≥48.351 px en api-390.
Contra el prototipo renderizado localmente, sin la
referencia del kit, las seis filas siguen en FAIL (1,504 %,
5,638 %, 1,838 %, 8,029 %, 5,291 % y 16,151 %, en el orden de
la tabla): el suelo solapa solo una fracción menor del
exceso de catalogo-390 y de api-390 y no los explica.

## Recorridos reales (navegador contra el binario Rust)

Los nueve recorridos pasan; cada afirmación de la UI se
contrasta contra CLI (`capabilities discover/describe --json`)
y contra la API local sobre el mismo binario y almacén, y el
diff de árbol prueba que la navegación no escribió nada:

1. `catalogo_completo_y_detalle`: pestaña con el conteo
   servido (pestaña, «52 capacidades», ids en orden, títulos y
   distintivos por fila contra CLI); detalle de `task.edit` y
   de `capabilities.describe` campo a campo contra API y CLI
   `describe` (obligatorios, propiedades, condicionales,
   permiso, efecto, versión, handles, ayuda CLI,
   disponibilidad 200); cero botones en el detalle.
2. `busqueda_y_restauracion`: buscar «task.edit» filtra como
   el haystack servido (CLI), buscar sin resultados deja
   «0 capacidades» y al limpiar se restaura el catálogo.
3. `perfil_solo_lectura_denied` (**negativo AC3**): con el
   perfil de solo lectura el conteo del cuerpo es el servido
   de ese perfil (22) y la pestaña sigue mostrando el total
   declarado (52), que su nombre accesible/título distingue
   como «declaradas en total» frente a las disponibles, las de
   escritura llevan «No disponible» y al
   seleccionar `task.edit` el detalle muestra el motivo real
   403 `permission-denied` y la alternativa (perfil completo),
   contrastado por API y CLI `describe`, con **cero botones
   de acción habilitados**: nunca se ofrece como activa.
4. `superficie_webmcp_ausente` (**negativo AC3 por
   superficie**): con WebMCP el conteo es el servido (3) y
   `task.next` se muestra ausente `not-on-surface` (404) con
   la alternativa de sus superficies declaradas (CLI, MCP),
   contrastado por API y CLI, también sin botón habilitado;
   sus campos se pintan desde el registro declarado, marcados
   ausentes en este contexto.
5. `api_local_drawer`: perfil/versión/conteo servidos,
   extremos reales y límites documentados, áreas sin
   catalogar; foco al botón de cierre al abrir, Tab desde el
   último control del drawer vuelve al primero y Shift+Tab
   desde el primero vuelve al último (trampa de foco,
   `tab_from_last_focusable_wraps_to_first_in_drawer` y
   `shift_tab_from_first_focusable_wraps_to_last_in_drawer`),
   Escape cierra y restaura el foco al botón API local, el
   fondo también cierra.
6. `consola_declarada_r9_19`: abrir Consola JSON declara
   R9-19 sin simular la consola ni cambiar de pestaña.
7. `movil_lectura`: a 390×844 sin desbordamiento horizontal y
   con el drawer a ancho completo dentro del viewport.
8. `clasico_renderiza`: con el marco apagado se ve la vista
   declarada y ninguna raíz Studio.
9. `sin_escritura_en_navegacion`: el árbol completo de la
   copia workspace queda byte a byte idéntico tras todos los
   recorridos (SHA-256 por fichero, salvo lo excluido por
   construcción como en la familia).

## Negativos ejecutados

- **Herramienta ausente o denegada (UI + API + CLI).** En el
  recorrido 3, `task.edit` en solo lectura: la UI muestra el
  403 real con motivo y alternativa y ningún botón habilitado
  que finja ejecutarla; en el recorrido 4, `task.next` en
  WebMCP: ausente 404 `not-on-surface` con alternativa de
  superficies. Ambos veredictos se repiten por API
  (`describe`) y por CLI (`capabilities describe`) sobre el
  mismo binario, con el árbol sin cambios.
- **La diferencia frente a las 52 de referencia, justificada
  con datos** (`catalog_dump`): el conjunto de ids servido en
  local completo coincide con la fotografía del prototipo
  (52, mismos ids y mismo orden, volcado desde la página del
  kit renderizada localmente), pero el conteo visible nunca
  nace de esa foto: sale de `discover` por contexto —solo
  lectura 22, escritura sola 30, CLI 50, MCP 48, WebMCP 3,
  hospedado 0— y las 46 filas con canales distintos SDK/API
  del prototipo quedan sin esos distintivos porque el
  catálogo Rust no declara handle SDK ni API (handles
  `cli`/`mcp`/`webmcp`).
- **Veredictos por API directa** (`negatives_api`, 17 checks):
  `discover` API = CLI campo a campo en completo, solo
  lectura y WebMCP; `describe` disponible 200, denegado 403
  `permission-denied`, ausente por superficie 404
  `not-on-surface`, ausente desconocida 404
  `unknown-capability`; sin `id` 400; `permission`/`surface`/
  `version` inválidos 400; `version=99` 200 con count 0 y
  `versionStatus unsupported` (sin inventar versión); CLI
  hospedado: discover 0, conocida denegada `hosted-profile`,
  desconocida ausente (la distinción se conserva); CLI
  `describe --version 99` ausente `unsupported-version`. Todo
  sin escribir (árbol idéntico antes/después).

## Excepciones propuestas (revisión independiente)

Verbatim en `exceptions` del recibo. En resumen: el exceso
numérico de las seis filas descompuesto por slices
distinguiendo dato (títulos servidos en inglés, distintivos
sin SDK/API, cuerpo real del drawer frente a la demo del
prototipo, fondo de coordinación servida) de presentación
acotada (selector de perfil sin rect de prototipo, alcance
oculto solo en móvil-catalogo para no desplazar la caja 29 px
medidos, filas móviles a 12 px), el suelo del rasterizador del
kit ya sobre presupuesto en tres filas sin candidato —con su
descomposición por solape suelo∩candidato y el FAIL mantenido
también contra el prototipo local (sección «Tabla visual»)—,
el
alcance exacto del perfil hospedado (solo CLI; la UI local
nunca lo pide) y la consola JSON declarada a R9-19 sin
ejecución ofrecida.

## NOT_RUN

- Lector de pantalla real (sin lector en el arnés); roles,
  `aria-label`, `aria-pressed` y foco sí se ejercitan por DOM
  (foco al abrir el drawer, trampa Tab/Shift+Tab dentro de él y
  restauración al cerrarlo, asertados).
- Pintura del anillo de foco (su anillo no se aserta en píxeles).
- Navegador hospedado gated (el veredicto hospedado se cubre
  por CLI/API en `negatives_api`, no por recorrido).
- Consola JSON ejecutable (R9-19; aquí declarada).
- Modo de un solo proyecto sin workspace (misma maqueta; la
  evidencia es sobre la copia workspace de laboratorio).
- Corrección independiente del cotejo (esta es la primera
  evidencia de R9-18).

## Riesgos

- El catálogo deriva la disponibilidad del contexto
  presentado: en solo lectura las operaciones de escritura se
  conservan visibles como no disponibles (con motivo y
  alternativa al seleccionarlas) en vez de ocultarse; el
  conteo visible del cuerpo es siempre el de disponibles de
  ese contexto (22 en solo lectura), mientras la pestaña
  muestra el total declarado sin filtrar (52 también allí),
  desambiguado en su nombre accesible/título y en esta
  evidencia; quien busque una operación denegada la
  encuentra denegada, nunca activa ni ausente en silencio.
- El servidor local fija `profile: local` en
  discover/describe: el veredicto hospedado solo puede verse
  por CLI; el drawer lo declara como límite en vez de fingir
  un selector de perfil hospedado que la superficie local no
  puede servir.
- Los títulos y distintivos servidos (inglés del MCP, handles
  cli/mcp/webmcp) son la autoridad de `capabilities.rs`:
  traducirlos o añadir distintivos SDK/API en el cliente
  sería inventar contrato; la diferencia visual queda
  medida en slices y propuesta como excepción de dato.

## Reejecución

```sh
# Recibo completo (binario build-once del HEAD en el target dedicado):
CARGO_TARGET_DIR=/var/mnt/DiscoChino2-fast/cargo-targets-hdb327 \
  python3 compat/runner/hdb327_receipt.py
# Solo verificación del recibo / autoprueba offline:
python3 compat/runner/hdb327_receipt.py --verify compat/evidence/hdb-327/receipt.json
python3 compat/runner/hdb327_receipt.py --self-test
# Focal persistido:
CARGO_TARGET_DIR=/var/mnt/DiscoChino2-fast/cargo-targets-hdb327 \
  CARGO_BUILD_JOBS=2 cargo test -p hodei-boards --test capability_traversal \
  s24_studio_continuity_52_catalog_and_negative_controls -- --exact
```

## Artefactos

`receipt.json` (recibo firmado por contenido),
`reference-manifest.json` (verificación SHA-256 del kit R9),
seis capturas del candidato (`catalogo-*`, `api-*`) y
`capability-traversal.txt` (salida del focal Rust).
