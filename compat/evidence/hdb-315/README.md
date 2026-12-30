# HDB-315 — Conservar preferencias, diagnóstico y avisos legales (R9-25)

Evidencia de la entrega Studio de ajustes por grupos (proyecto,
preferencias, copia y recuperación y Acerca de y avisos legales),
tema, densidad, recuperación optativa acotada a preferencias y
diagnóstico de claves sin escribir, sobre el binario Rust, con el
arnés [`compat/runner/hdb315_receipt.py`](../../runner/hdb315_receipt.py)
(derivado de HDB-313; corrección `0047` tras el dictamen goldfish).
Sin push, sin merge y sin cierre de la tarea: la revisión
independiente decide sobre las excepciones.

## Veredictos separados

- **Integridad del arnés: PASS.** Referencias del kit verificadas por
  SHA-256 (138), semilla/CLI sin discrepancias en ambas corridas
  (16 tareas cotejadas, 0 mismatches), determinismo run1/run2 en los
  12 casos (Δ % = 0,0), aislamiento del backlog del usuario y del
  árbol (sin cambios fuera de `evidence/` y del propio arnés),
  `--verify` y `--self-test` en verde. Salida de la corrida final:

  ```text
  HDB315 visual settings 1440x900: DIFERENCIA pct=1.196 edge_max=0.0 flat_max=0
  HDB315 visual diagnostico 1440x900: REQUIERE_REVISION pct=0.57 edge_max=0.0 flat_max=0
  HDB315 visual oscuro 1440x900: DIFERENCIA pct=1.204 edge_max=0.0 flat_max=0
  HDB315 visual compacto 1440x900: DIFERENCIA pct=1.359 edge_max=0.0 flat_max=0
  HDB315 visual settings 1280x720: DIFERENCIA pct=1.293 edge_max=0.0 flat_max=0
  HDB315 visual diagnostico 1280x720: REQUIERE_REVISION pct=0.713 edge_max=0.0 flat_max=0
  HDB315 visual oscuro 1280x720: DIFERENCIA pct=1.296 edge_max=0.0 flat_max=0
  HDB315 visual compacto 1280x720: DIFERENCIA pct=1.462 edge_max=0.0 flat_max=0
  HDB315 visual settings 390x844: DIFERENCIA pct=3.527 edge_max=0.0 flat_max=0
  HDB315 visual diagnostico 390x844: REQUIERE_REVISION pct=0.72 edge_max=0.0 flat_max=0
  HDB315 visual oscuro 390x844: DIFERENCIA pct=3.537 edge_max=0.0 flat_max=0
  HDB315 visual compacto 390x844: DIFERENCIA pct=3.51 edge_max=0.0 flat_max=0
  HDB315 product verdict: FAIL (...)
  HDB315 harness integrity: PASS failures=[]
  ```

- **Producto: FAIL numérico en `settings`/`oscuro`/`compacto`;
  `diagnostico` PASS en los tres tamaños.** Bordes DOM a 0,0 px en
  los 12 casos y planos a 0 en los 12 (tras el parche `0047`, el
  párrafo de copia ocupa el mismo número de líneas que el del
  prototipo en cada tamaño). El exceso sobre el 1 % es texto
  honesto y datos reales frente al laboratorio (descompuesto por
  slices por debajo): caja de copia, línea de proyecto y etiquetas
  de alcance real. Veredicto de producto en el recibo: `FAIL`,
  pendiente de la revisión independiente como excepción justificada
  por alcance honesto.

## Superficie entregada

Parches `0046` (entrega) y `0047` (corrección del dictamen) sobre la
serie `0001..0045`, bundle reconstruido con `all_match: true` (47
parches; focal persistido en `capability-traversal.txt`:
`capability_traversal` 9/9 con el conteo actualizado a 47 en
`crates/hodei-boards/tests/capability_traversal.rs`). Sin cambios
en el backend Rust: la superficie reutiliza los contratos ya
entregados.

- `StudioSettings.tsx`: con la navegación Studio, Ajustes se
  renderiza por grupos — proyecto (nombre y prefijo reales, línea
  de directorio real, «Proyecto y definición de terminado» que
  alcanza el formulario clásico bajo los grupos y «Nuevo proyecto»
  que abre el cajón de alta de HDB-313), preferencias («Cambiar
  tema» y «Alternar densidad» sobre los almacenes ya entregados
  `backlog-theme` de la píldora de HDB-310 y `hodei.taskDensity`
  del tablero de HDB-244/311, sin segundo almacén), copia y
  recuperación (diagnóstico de claves sin escribir con informe
  descargable, guardar copia local de preferencias, recuperar con
  validación estricta y confirmación explícita, exportar solo el
  alcance de preferencias y restablecer preferencias) y Acerca de
  y avisos legales con los mismos textos y `data-testid` de
  HDB-277. El formulario clásico de configuración (con su
  sección Server) queda bajo los grupos; la página clásica sin
  Studio queda intacta.
- `studio-settings.css`: métricas del prototipo (`#workspace`,
  `.box` con `--studio-gap`, `.stack`, `p{margin:6px 0 12px}`),
  tokens oscuros del prototipo bajo `.dark` y densidad compacta
  real (`--studio-gap: 10px`, `padding-top: 12px`).
- Alcance de preferencias exportable (esquema
  `hodei-boards/preferences`, versión 1): `theme`, `density` y
  `actor` locales. Nada más viaja en la copia.
- Corrección `0047`: el párrafo de alcance se alarga con texto
  verdadero («los proyectos», «servidor local») para ocupar dos
  líneas a 1280×720 como el prototipo sin cambiar a 1440×900
  (1 línea) ni a 390×844 (4 líneas); «Diagnóstico local» y
  «Recuperar copia local» igualan las etiquetas del prototipo que
  ya describían el flujo real; el icono de densidad pasa a ser el
  `rows-3` del prototipo (recto y separadores en 9/15) y el rojo
  de «Restablecer preferencias» se declara con especificidad sobre
  la regla base de botones para aplicar también en tema claro
  (`#c63d47` = (198,61,71): 437 px rojizos candidatos frente a 391
  de la referencia en claro).

## Regiones entregadas y medidas (AC4/AC5)

- `settings`/`oscuro`/`compacto`: el rect `#workspace` del
  prototipo (área principal bajo la cabecera Studio). El grupo
  Acerca de y el formulario clásico quedan bajo los tres grupos
  del prototipo, fuera de la región, salvo en `compacto` a
  1440×900, donde la caja Acerca de asoma al pie de la región
  (ver excepciones).
- `diagnostico`: el panel lateral medido del prototipo
  (`x=[W-540,W)` en escritorio; viewport completo en móvil). La
  página atenuada no entra.

| Caso | 1440×900 | 1280×720 | 390×844 |
| --- | --- | --- | --- |
| settings | 1,196 % DIFERENCIA | 1,293 % DIFERENCIA | 3,527 % DIFERENCIA |
| oscuro | 1,204 % DIFERENCIA | 1,296 % DIFERENCIA | 3,537 % DIFERENCIA |
| compacto | 1,359 % DIFERENCIA | 1,462 % DIFERENCIA | 3,510 % DIFERENCIA |
| diagnostico | 0,570 % REQUIERE | 0,713 % REQUIERE | 0,720 % REQUIERE |

Bordes DOM: Δ máx. 0,0 px en los 12 casos. Planos: Δ máx. 0 en los
12 casos. Sin controles interactivos ausentes en las regiones
(`absent_interactive_controls` vacío en los 12 casos del recibo).

Descomposición por slices con unión candidato/prototipo
(run1 = run2). El último grupo de cada estado, `resto_region`,
cubre el rect completo de la región **por construcción**, así que
el resto no atribuido es 0 por construcción y no una medición
independiente: el residuo medido es el conteo del propio grupo
`resto_region` (fondo y huecos fuera de todo rect de elemento), y
la suma de grupos cuadra con el total de la región:

- `settings` 1440: cabecera 0, linea_proyecto 1186
  («project-hod» frente a «Rubentxu/hodei-boards · Plataforma»),
  btn_densidad 0 (icono `rows-3` ya igualado), btn_diagnostico 30
  (residuo de icono; la etiqueta «Diagnóstico local» ya es la del
  prototipo), btn_guardar_copia 1168, btn_recuperar 4 (etiqueta
  «Recuperar copia local» ya igualada), btn_exportar 976,
  btn_restablecer 1039 (glifos de la etiqueta honesta; el rojo
  (198,61,71) ya aplica en claro) y caja_copia 7715 (título
  «Copia y recuperación» y párrafo de alcance honesto frente a
  «Datos del laboratorio»); total 1,196 %. `oscuro` 1440 repite
  los mismos grupos (caja_copia 7737, linea_proyecto 1206,
  btn_restablecer 1083; total 1,204 %). `compacto` 1440 suma
  resto_region 1648, que es la caja Acerca de asomando al pie de
  la región (ver excepción de región); total 1,359 %. A
  1280×720 el párrafo ocupa 2 líneas en ambos lados (41,44 px
  medidos) y solo entra completo el botón de diagnóstico de la
  caja (30 px): guardar asoma 6,8 px de borde sin glifos
  (y=713,2–750 frente al corte en 720) y recuperar/exportar/
  restablecer quedan bajo el pliegue (slices 0); settings suma
  linea_proyecto 1186 + btn_diagnostico 30 + caja_copia 7708
  (1,293 %). En móvil (390×844): caja_copia 7863,
  linea_proyecto 1186, btn_guardar_copia 1168 y btn_diagnostico
  30; recuperar entra parcialmente (y=819,2–856,1 frente al
  corte en 844) con slice 0 porque su etiqueta ya iguala a la
  del prototipo, y exportar/restablecer quedan bajo el pliegue
  (0 px). Total 3,527 % sobre la región menor.
- `diagnostico` (PASS): resumen 58 px (las cifras reales de
  claves «14» frente a «16» del laboratorio), hallazgos 741 px
  (texto vacío honesto «Sin incidencias en las claves revisadas.»
  frente a «…en los controles de ejemplo.») y nota 1973 px en
  escritorio / 1571 px en móvil (texto de lectura honesto). Los
  tres tamaños quedan bajo el 1 % con bordes y planos a 0.

El rasterizador local reproduce el kit al 0,000 % en
`settings`/`compacto` y con 816 px constantes en `diagnostico`
(`visual.same_rasterizer_kit_vs_local`); en `oscuro` difiere en
el botón «Cambiar tema» (3,811 % en 1440), cuya captura del kit
lleva el hover de la activación del tema: la captura candidata
reproduce ese estado con hover real y el slice `btn_tema` queda
a 0 px con planos a 0. Es diferencia de estado de captura del
prototipo, no del candidato.

## Recorridos (reales, con relectura tras cada escritura)

Los siete en PASS, con la salida persistida en el recibo:

1. `preferencias_grupo_y_reinicio` (AC2): en un perfil limpio se
   alterna densidad a compacta y tema a oscuro desde el grupo de
   preferencias, se cambia el actor local con el selector del
   rail («Ane») y se guarda el grupo clásico (nombre del proyecto
   «Hodei Boards R925») con `settings-save`. Tras reiniciar el
   servidor en el mismo puerto y origen, el mismo perfil relee
   tema oscuro, densidad compacta, actor y nombre guardado; la
   API de configuración confirma el nombre en ambas lecturas.
2. `exportar_y_recuperar_aislado` (AC2/AC3): tras poner oscuro y
   compacto desde la UI, «Exportar preferencias» descarga
   `hodei-preferencias.json` con el alcance exacto
   `{theme: dark, density: compact, actor: Ilargia}`. El escaneo
   persistido del contenido exportado no halla patrones de
   secreto (`secret|token|password|api-key|bearer|…`), ni rutas
   absolutas (`/var/`, `/home/`, `/tmp/`, `C:\`), ni claves de
   otros proyectos (`HOD-`/`PK-`/`ND-` ausentes). En un perfil de
   navegador aislado (contexto nuevo, sin preferencias) la copia
   se aplica por archivo con confirmación explícita y el perfil
   queda en oscuro/compacto/Ilargia, mientras el hash SHA-256 de
   la tienda viva es idéntico antes y después y el primer perfil
   no cambia. «Restablecer preferencias» en el perfil aislado
   vuelve a tema claro, densidad cómoda y actor sin definir.
3. `copia_guardada_local` (AC2): «Guardar copia de preferencias»
   guarda la copia en este navegador (estado visible y contenido
   persistido en el recibo); tras cambiar la densidad, aplicar
   la copia guardada con confirmación restaura la compacta.
4. `copias_invalidas_rechazadas` (AC3): cinco copias inválidas —
   corrupta (no JSON), esquema ajeno, versión 999, campos
   contrabandeados (secreto en raíz y dato de proyecto en
   preferencias) y tema fuera de alcance («neon») — se rechazan
   con `studio-settings-recover-error`, sin abrir el diálogo de
   confirmación, con las preferencias intactas en los cinco
   casos y con el hash de la tienda idéntico antes y después.
5. `diagnostico_homonimas_sin_escribir` (AC2/AC3): creadas por
   CLI dos tareas con el mismo título en HOD y PK
   («Clave homonima R925», HOD-116 y PK-103), el diagnóstico
   lista «HOD-116, PK-103 · título repetido entre proyectos:
   Clave homonima R925» con su resumen de claves, el informe
   descargable contiene el mismo hallazgo, el hash de la tienda
   es idéntico antes y después y la CLI relee ambas tareas.
6. `acerca_avisos_y_clasico` (AC1): el grupo Acerca de abre los
   tres avisos de HDB-277 (`settings-about-mit/ofl/transitive`
   con sus textos: MIT con su concesión, OFL completa SIL 1.1 y
   la línea de `boolbase@1.0.0` tal cual está entregada, sin
   texto ISC inventado); `/legal/Geist-OFL.txt` responde 200 con
   el SHA-256 del fichero embebido y `/legal/NOTICE-web.md`
   contiene esta entrega. Sin Studio, Ajustes vuelve a la
   página clásica con el mismo Acerca de y sin superficie Studio.
7. `alta_proyecto_desde_ajustes` (AC1): «Nuevo proyecto» abre el
   cajón de alta de HDB-313 desde Ajustes y Escape lo cierra.

Negativos API directos (persistidos): listado del workspace con
los tres proyectos servidos, configuración del proyecto HOD
legible, rutas legales con contenido y hash cotejados (ver
`negatives_api` en el recibo). La recuperación ejercitada nunca
escribe en el servidor salvo confirmación explícita y entonces
solo preferencias de este navegador; así se declara en el panel
de recuperación («no sustituye la copia de seguridad del
servidor») y en el diálogo de confirmación.

Este arnés **no usa MCP**: cada campo afirmado se leyó de la
superficie pública (UI con ratón/teclado, descargas reales,
`localStorage` del perfil) o de la API local del servidor Rust,
con relectura CLI de las tareas homónimas.

## Excepciones propuestas para revisión independiente

1. **Regiones**: `settings`/`oscuro`/`compacto` terminan en el
   rect `#workspace` del prototipo; Acerca de y el formulario
   clásico se renderizan bajo los grupos con datos reales pero
   no se comparan, salvo en `compacto` a 1440×900, donde la
   caja Acerca de asoma al pie de la región: la caja de copia
   compacta termina en y=835,83 y la región en y=900, así que
   el borde superior y el título de Acerca de (desde y≈847,8)
   se comparan contra el fondo del prototipo; ese resto es el
   `resto_region` de 1648 px medido por slices (en
   `settings`/`oscuro` a 1440 la caja queda bajo el pliegue y
   el resto es 0). A 390×844 entran en región «Diagnóstico
   local» y «Guardar copia de preferencias» completos y
   «Recuperar copia local» parcialmente (empieza en y=819,2 y
   la región termina en 844); «Exportar preferencias» y
   «Restablecer preferencias» quedan bajo el pliegue en ambos
   lados (0 px medidos), y a 1280×720 solo entra completo el
   botón de diagnóstico de la caja. `diagnostico` sí incluye
   todo el contenido visible de su panel.
2. **Dato frente a laboratorio (proyecto)**: la línea real es el
   directorio servido (`project-hod`) sin equipo, porque Rust no
   persiste un campo de equipo por proyecto. El slice
   `linea_proyecto` la mide por separado (1186 px en claro y
   1206 px en oscuro en todos los tamaños).
3. **Grupo de copia honesto**: título, párrafo y las etiquetas
   que declaran el alcance real de preferencias (solo este
   navegador, sin tocar proyectos ni sustituir la copia de
   seguridad del servidor) frente al espacio completo del
   laboratorio del prototipo. Es el grueso del exceso numérico
   (caja_copia 7715 px a 1440 y ~1000–1170 px en las etiquetas
   «Guardar copia de preferencias», «Exportar preferencias» y
   «Restablecer preferencias»; ver descomposición). Las
   etiquetas igualables sin mentir ya igualan al prototipo
   («Diagnóstico local»: 30 px residuales de icono; «Recuperar
   copia local»: 4 px), el icono de densidad es el `rows-3` del
   prototipo (slice 0) y el rojo de restablecer aplica en claro
   y en oscuro. Copiar el texto del laboratorio cerraría el
   numérico a costa de mentir sobre el alcance: no se hace.
4. **Hover en `oscuro`**: la referencia lleva el hover de la
   activación del tema sobre «Cambiar tema»; la captura
   candidata lo reproduce con hover real (slice `btn_tema` a
   0 px, planos a 0; medido, no presupuesto).
5. **Panel de recuperación sin referencia**: ningún estado de
   Visual.csv compara el panel de recuperación (archivo,
   contenido pegado y copia guardada); se ejercita en los
   recorridos 2–4 y no entra en ninguna región.

## NOT_RUN y riesgos

- NOT_RUN: lector de pantalla real (sin SR en el entorno; queda
  la evidencia de foco/teclado/ARIA de los recorridos), diálogo
  nativo de archivos del sistema operativo (la recuperación por
  archivo se ejercita con `set_input_files` sobre el input real)
  y modo hosted del servidor (los recorridos usan el servidor
  local; el alcance de preferencias es del navegador en ambos
  modos).
- Las preferencias viven solo en el navegador: limpiar los
  datos del sitio las pierde y la copia exportada es el alcance
  permitido para conservarlas fuera; reiniciar el servidor no
  las toca porque no hay almacén de servidor que reiniciar (el
  recorrido 1 lo ejercita en el mismo origen y perfil).
- La recuperación de preferencias es optativa y acotada a este
  navegador: nunca reemplaza datos de proyectos ni sustituye la
  copia de seguridad del servidor, y así se declara en la UI.
- El diagnóstico de claves cubre claves completas repetidas y
  títulos homónimos entre proyectos servidos leídos por la API;
  no reproduce los controles internos del prototipo
  (dependencias, evidencias o reservas), que no forman parte de
  la superficie de claves de R9-25.

## Reproducción e integridad

```sh
cargo build --release --target x86_64-unknown-linux-gnu -j2 -p hodei-boards
python3 compat/runner/hdb315_receipt.py --kit /tmp/muse-r9-PeScm1
python3 compat/runner/hdb315_receipt.py --verify compat/evidence/hdb-315/receipt.json --kit /tmp/muse-r9-PeScm1
python3 compat/runner/hdb315_receipt.py --self-test
cargo test -p hodei-boards --test capability_traversal -j2
```

El focal pasó: `capability_traversal` 9/9 con 47 parches (salida
en `capability-traversal.txt`). Las capturas candidatas
`settings|diagnostico|oscuro|compacto-{1440,1280,390}.png`, el
manifiesto de referencias y el recibo con digest están en esta
carpeta.
