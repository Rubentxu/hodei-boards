# Aviso de deuda nueva (HDB-128, R2-DT-18)

Extensión incremental del runner local (PipelineK) tras DT-16: el
selector por impacto (`scripts/impact_select.py`, modo sombra) sigue
sin omitir suites; este aviso se suma a su lado en la etapa
`impact-selection` de `pipeline.kts` y cubre, como piloto, el
recorrido de edición CLI y el catálogo de capacidades:

- `crates/hodei-boards/src/cli.rs`
- `crates/hodei-boards/src/task_edit_command.rs`
- `crates/hodei-boards/src/capabilities.rs`

La herramienta es `scripts/debt_warn.py` (solo biblioteca estándar,
sin descargas) y sus pruebas viven en `scripts/test_debt_warn.py`.
El escaneo es estático: lee esos tres ficheros y no invoca ninguna
compilación, así que el coste añadido al gate rápido se mide sin
repetir compilación (ver «Medir el coste añadido»).

El código se organiza en tres capas (HDB-145): los **detectores**
reconocen observaciones sobre el código vivo (sin comentarios, sin
contenido de literales y sin ítems `#[cfg(test)]`, conservando
desplazamientos y líneas); la **evaluación** compara esas
observaciones con la baseline y con métricas de ejecuciones
compatibles aportadas por el llamante; la **salida** solo clasifica
e imprime el informe. `check` no ejecuta ninguna suite ni escribe
nada: consume el fichero de métricas de una ejecución previa de
`measure` (o del pipeline) y nunca regenera la baseline; solo los
comandos explícitos `write-baseline` y `retire` modifican ficheros.

## Semántica de trinquete (ratchet)

- Lo ya registrado en `scripts/debt-baseline.json` es **legado**:
  se informa y nunca hace fallar. Un cambio neutral pasa aunque la
  deuda histórica siga presente (media `cli.rs`, un `thread::sleep`
  ya contado, etc.).
- Un hallazgo bloqueante **nuevo** hace fallar `check` (salida 1) e
  informa regla, archivo, sujeto, detalle y reproducción. Cada
  hallazgo lleva su clase de evidencia (`kind=`): `structural`
  (capacidad anunciada sin manejador o duplicada en el código vivo),
  `textual` (conteo o tamaño) o `measured` (métricas de ejecución);
  la reproducción de una regresión medida incluye además
  `--metrics-current <fichero>`, sin confundirla con la estructural.
- Los comentarios, el contenido de literales y los fixtures
  `#[cfg(test)]` son **inocuos**: nunca cuentan como patrones
  caros, nunca son declaraciones de capacidad y un literal en un
  comentario tampoco satisface un manejador. Una capacidad
  sintética construida en un test no bloquea el gate.
- El conteo textual de patrones caros y el crecimiento de líneas
  son **avisos contextuales** que nunca bloquean: el volumen de
  texto no es evidencia de coste medido. Una regresión de coste
  solo bloquea como `gate-cost-regression`, con muestras
  suficientes (≥3) en ambos lados y mediana actual por encima de
  toda muestra baseline. Ningún límite arbitrario de líneas se
  inventa: cada umbral es la medida registrada en la baseline.
- Si faltan datos de tiempo, el informe lo declara: línea
  `MEASUREMENT no-measurement|insufficient-samples|measured` y una
  línea `COST name=… status=… baselineMedian=… currentMedian=…`
  por métrica comparada (`no-measurement`, `missing-samples`,
  `insufficient-samples`, `stable`, `no-baseline`). Sin métricas
  actuales no hay comparación ni bloqueo por coste; tampoco se
  inventa ninguna cifra.

## Catálogo de reglas

| Regla | Nivel | ¿Retirable? | Qué detecta |
| --- | --- | --- | --- |
| `unhandled-capability` | Bloqueante | No | El catálogo anuncia en código vivo una capacidad cuyo `cli_help` no tiene literal de despacho en `cli.rs`: capacidad anunciada sin manejador. |
| `duplicate-capability` | Bloqueante | No | El mismo id de capacidad declarado más de una vez en código vivo (deriva frente a la declaración única). |
| `textual-cost-signal` | Aviso | Sí | Crece el conteo en código vivo de un patrón caro conocido (`thread::sleep`, `Command::new(`, `process::Command`) sobre su conteo medido en la baseline. Señal contextual: no es una regresión medida. |
| `gate-cost-regression` | Bloqueante con evidencia estable | No | La mediana actual medida del paso supera todas las muestras baseline, con ≥3 muestras por lado. |
| `file-growth` | Aviso | Sí | Un fichero del piloto creció sobre su baseline de líneas. El tamaño por sí solo no es evidencia de deuda. |
| `gate-cost-drift` | Aviso | Sí | El tiempo se movió sin evidencia estable, o no pudo compararse (sin métricas actuales, muestras ausentes en un lado o <3 por lado); la ausencia se declara en las líneas `MEASUREMENT`/`COST`. |

La antigua `cost-regression` (conteo textual bloqueante) desaparece:
desde HDB-145 ese conteo es `textual-cost-signal` (aviso) y el
bloqueo por coste exige la regresión medida `gate-cost-regression`.

Las reglas bloqueantes sin evidencia estable no existen a
propósito: bloquear por ruido o por un número de líneas inventado
penalizaría el legado y enseñaría a ignorar el aviso.

## Uso

```sh
# Gate rápido (lo que corre pipeline.kts): exit 0 salvo deuda nueva bloqueante
python3 scripts/debt_warn.py check

# Con métricas actuales medidas (comparación estable si hay >=3 muestras por lado)
python3 scripts/debt_warn.py measure --out /tmp/hdb128-metrics.json
python3 scripts/debt_warn.py check --metrics-current /tmp/hdb128-metrics.json

# Catálogo de reglas
python3 scripts/debt_warn.py rules
```

Salidas: `0` sin hallazgos bloqueantes nuevos; `1` con deuda nueva
bloqueante; `2` error tipado de configuración (baseline ausente,
fichero del piloto ausente, retirada inválida...), siempre como
`ERROR ...` y nunca como traza.

Cada hallazgo se imprime como:

```
NEW-BLOCKING rule=unhandled-capability kind=structural file=crates/hodei-boards/src/capabilities.rs subject=task.teleport line=12
  detail: cli help probe ['task', 'teleport'] has no dispatch literal in crates/hodei-boards/src/cli.rs: missing ['teleport']
  repro: python3 scripts/debt_warn.py check --root <root> --baseline <baseline>
```

Una regresión medida se distingue en el propio informe: lleva
`kind=measured`, el detalle cita las medianas medidas y el `repro:`
añade `--metrics-current <fichero>`; tras los hallazgos, el informe
cierra con `MEASUREMENT …`, las líneas `COST …` por métrica y el
`VERDICT …`.

La reproducción de una detección sembrada es ejecutar la prueba
correspondiente (`python3 scripts/test_debt_warn.py`) y repetir el
comando `repro:` sobre el árbol sembrado.

## Actualizar la baseline (aceptar deuda de forma explícita)

```sh
python3 scripts/debt_warn.py write-baseline --metrics /tmp/hdb128-metrics.json
```

Esto regenera legado, conteos y métricas desde el árbol actual y
conserva las retiradas registradas. El diff de la baseline es
revisable: aceptar deuda nueva debe verse como un cambio deliberado
en la revisión, nunca como un efecto silencioso. Si el diff incorpora
un `unhandled-capability` nuevo, la respuesta correcta es añadir el
manejador o retirar la declaración, no re-baselinarla.

## Cómo retirar una regla sin ocultar fallos funcionales

Retirar una regla significa dejar de informar sus hallazgos como
avisos nuevos; **no** borra la evidencia: los hallazgos de una regla
retirada siguen visibles en la salida como `RETIRED visible`.

Procedimiento:

```sh
python3 scripts/debt_warn.py retire file-growth \
  --reason "ruido mientras cli.rs se parte en módulos (HDB-xxx)" \
  --owner "equipo hodei-boards" --date 2026-12-26
```

Motivo, responsable y fecha son obligatorios y quedan registrados
en `retiredRules` dentro de `scripts/debt-baseline.json`.

Límite duro: las reglas funcionales (`unhandled-capability`,
`duplicate-capability`, `gate-cost-regression`) **no son
retirables**. La señal textual (`textual-cost-signal`) sí lo es,
porque es ruido contextual por diseño y nunca evidencia bloqueante. `retire` las rechaza
con error tipado, y `check` rechaza cualquier baseline que intente
retirarlas. Retirarlas taparía una capacidad anunciada sin
manejador o una regresión de coste funcional/fallo real tras una
configuración inocua: es exactamente el fallo que este mecanismo
existe para evitar. Si una regla funcional produce ruido, la salida
es ajustar su exigencia de evidencia en código y pruebas (p. ej. el
número de muestras estables), no silenciarla. Solo las reglas
advisory (`textual-cost-signal`, `file-growth`, `gate-cost-drift`)
—ruido textual, de tamaño o de tiempo sin evidencia— se pueden
retirar, y aun así quedan visibles.

## Medir el coste añadido al gate rápido

```sh
python3 scripts/debt_warn.py measure --samples 3
```

Mide, sin compilar nada, el escaneo estático (`debt-scan`, el coste
nuevo que aporta HDB-128) y las pruebas del selector preexistentes
(`selector-tests`, desde HDB-126). La línea `ADDED-COST` es el
coste añadido medido. Además, `measure` compara lo medido con la
baseline enviada (`MEASUREMENT …` y líneas `COST …` por paso) sin
escribirla nunca: comparar no es regenerar. Las muestras guardadas
en la baseline proceden de la máquina donde se generó; en otra
máquina la deriva de tiempos es aviso (`gate-cost-drift`), no
bloqueo, hasta contar con evidencia estable comparable, y sin
fichero `--metrics-current` el `check` declara `no-measurement`
en vez de fingir una comparación.

El flujo previsto separa medición y evaluación: `measure` mide una
vez y guarda el JSON; `check --metrics-current <json>` compara ese
coste propio ya observado con la baseline sin reejecutar ninguna
suite. Las métricas compatibles son las que produce `measure`
(`samplesS` por paso); un paso sin baseline se declara
`no-baseline` y un paso sin muestras, `missing-samples`.

## Alcance y límites conocidos

- Piloto limitado a edición CLI y catálogo (tres ficheros). Otros
  recorridos se incorporan añadiendo ficheros a `SCOPED_FILES` y
  reglas nuevas al catálogo, con la misma semántica de trinquete.
- La detección de manejador es estructural sobre el código vivo
  (literales de despacho en `cli.rs`, bloques literales de
  declaración): caza capacidades anunciadas sin ruta CLI, no
  sustituye al recorrido funcional real
  (`tests/capability_discovery.rs`), que sigue siendo la prueba de
  que el manejador existe. Una declaración construida por spread
  (`..base`) sin `cli_help` explícito no es un sitio de declaración
  textual y no se le atribuye la sonda del bloque siguiente.
- `textual-cost-signal` cuenta patrones caros conocidos en el
  código vivo del piloto (fuera de comentarios, literales y
  `#[cfg(test)]`); un coste nuevo por otra vía se detecta al añadir
  su patrón al catálogo, no antes, y solo bloquea si la medición
  de ejecuciones lo confirma (`gate-cost-regression`).
