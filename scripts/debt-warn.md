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

## Semántica de trinquete (ratchet)

- Lo ya registrado en `scripts/debt-baseline.json` es **legado**:
  se informa y nunca hace fallar. Un cambio neutral pasa aunque la
  deuda histórica siga presente (media `cli.rs`, un `thread::sleep`
  ya contado, etc.).
- Un hallazgo bloqueante **nuevo** hace fallar `check` (salida 1) e
  informa regla, archivo, sujeto, detalle y reproducción.
- Las métricas de tamaño y de tiempo son **avisos** hasta tener
  evidencia estable: el crecimiento de líneas nunca bloquea y una
  regresión de tiempo solo bloquea con muestras suficientes en
  ambos lados (ver reglas). Ningún límite arbitrario de líneas se
  inventa: cada umbral es la medida registrada en la baseline.

## Catálogo de reglas

| Regla | Nivel | ¿Retirable? | Qué detecta |
| --- | --- | --- | --- |
| `unhandled-capability` | Bloqueante | No | El catálogo anuncia una capacidad cuyo `cli_help` no tiene literal de despacho en `cli.rs`: capacidad anunciada sin manejador. |
| `duplicate-capability` | Bloqueante | No | El mismo id de capacidad declarado más de una vez (deriva frente a la declaración única). |
| `cost-regression` | Bloqueante | No | Crece el conteo de un patrón caro conocido (`thread::sleep`, `Command::new(`, `process::Command`) en un fichero del piloto, por encima de su conteo medido en la baseline. |
| `gate-cost-regression` | Bloqueante con evidencia estable | No | La mediana actual del paso supera todas las muestras baseline, con ≥3 muestras por lado. |
| `file-growth` | Aviso | Sí | Un fichero del piloto creció sobre su baseline de líneas. El tamaño por sí solo no es evidencia de deuda. |
| `gate-cost-drift` | Aviso | Sí | El tiempo se movió sin evidencia estable (sin métricas actuales o <3 muestras por lado), o no se pasaron métricas actuales habiendo baseline de tiempos. |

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
NEW-BLOCKING rule=unhandled-capability file=crates/hodei-boards/src/capabilities.rs subject=task.teleport line=12
  detail: cli help probe ['task', 'teleport'] has no dispatch literal in crates/hodei-boards/src/cli.rs: missing ['teleport']
  repro: python3 scripts/debt_warn.py check --root <root> --baseline <baseline>
```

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
`duplicate-capability`, `cost-regression`,
`gate-cost-regression`) **no son retirables**. `retire` las rechaza
con error tipado, y `check` rechaza cualquier baseline que intente
retirarlas. Retirarlas taparía una capacidad anunciada sin
manejador o una regresión de coste funcional/fallo real tras una
configuración inocua: es exactamente el fallo que este mecanismo
existe para evitar. Si una regla funcional produce ruido, la salida
es ajustar su exigencia de evidencia en código y pruebas (p. ej. el
número de muestras estables), no silenciarla. Solo las reglas
advisory (`file-growth`, `gate-cost-drift`) —ruido de tamaño o de
tiempo sin evidencia— se pueden retirar, y aun así quedan visibles.

## Medir el coste añadido al gate rápido

```sh
python3 scripts/debt_warn.py measure --samples 3
```

Mide, sin compilar nada, el escaneo estático (`debt-scan`, el coste
nuevo que aporta HDB-128) y las pruebas del selector preexistentes
(`selector-tests`, desde HDB-126). La línea `ADDED-COST` es el
coste añadido medido. Las muestras guardadas en la baseline
proceden de la máquina donde se generó; en otra máquina el
deriva de tiempos es aviso (`gate-cost-drift`), no bloqueo, hasta
contar con evidencia estable comparable.

## Alcance y límites conocidos

- Piloto limitado a edición CLI y catálogo (tres ficheros). Otros
  recorridos se incorporan añadiendo ficheros a `SCOPED_FILES` y
  reglas nuevas al catálogo, con la misma semántica de trinquete.
- La detección de manejador es estática (literales de despacho en
  `cli.rs`): caza capacidades anunciadas sin ruta CLI, no sustituye
  al recorrido funcional real (`tests/capability_discovery.rs`),
  que sigue siendo la prueba de que el manejador existe.
- `cost-regression` cuenta patrones caros conocidos en el piloto;
  un coste nuevo por otra vía se detecta al añadir su patrón al
  catálogo, no antes.
