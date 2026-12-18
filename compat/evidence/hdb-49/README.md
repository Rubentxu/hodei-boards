# HDB-49 (Agent Skills A07) — Medición del coste de validación

Baseline reproducible frío/caliente y selección por impacto con equivalencia
de garantías declarada. Runner: `compat/runner/hdb49_receipt.py`; recibo:
`receipt.json` (con logs por fase en `logs/`). Revisión medida:
`c28fa3a635181acb45946fdcf8ea596186d2cc45` (`origin/main`, rama `hdb-49/work`).
El árbol Rust medido es idéntico a esa revisión (`git diff c28fa3a -- crates
Cargo.toml Cargo.lock` vacío en el recibo); el árbol de trabajo solo difiere
en ficheros nuevos bajo `compat/` (este informe, el runner y sus logs).

## Protocolo exacto

Alcance completo: workspace entero, perfil dev, sin red. Separación de fases:
la compilación se mide con `--no-run --message-format=json` y la ejecución
corre después los binarios de test producidos (cwd = raíz del paquete, como
hace cargo). El conteo directo se contrasta con el comando canónico
`cargo test --offline --workspace --no-fail-fast` sobre el mismo target
(oráculo independiente del método de conteo).

| Fase | Comando exacto | Target |
|---|---|---|
| Compilar (frío y caliente) | `cargo test --offline --workspace --no-fail-fast --no-run --message-format=json` | `lab/tmp-hdb49/frio/` |
| Ejecutar | cada binario `test=true` del JSON anterior, sin flags de hilos | `lab/tmp-hdb49/frio/` |
| Cross-check canónico | `cargo test --offline --workspace --no-fail-fast` | `lab/tmp-hdb49/frio/` |
| Calentar selección | mismo comando de compilación | `lab/tmp-hdb49/caliente/` |
| Crítico (en cada demo) | `python3 compat/runner/run_compat.py self-test --output <tmp>`; `cargo test --offline -p hodei-boards-core compat`; `cargo test --offline -p hodei-boards --lib build_identity` | `lab/tmp-hdb49/caliente/` |

Entorno fijado por el runner: `CARGO_BUILD_JOBS=8` (declarado: el host tiene
64 vCPU pero ya estaba cargado; con 64 `rustc` en paralelo y 13–15 GiB
disponibles el riesgo de OOM era real), `RUSTC_WRAPPER=""` (la config global
del host activa `sccache`; un frío honesto no puede acertar la caché de otro
checkout), `TMPDIR=<tmp-base>/tmp` (fuera de todo repositorio Git: dos tests
ascienden desde `TMPDIR` buscando un repo, ver auditoría HDB-43) y
`NO_COLOR=1`. `/tmp` del sistema estaba al 100 %; todo vivió bajo
`lab/tmp-hdb49/` (fuera del árbol Git), como en HDB-43.

Máquina observada: Intel Xeon E5-2682 v4 @ 2,50 GHz, 64 vCPU, 94 GiB RAM
(≈80 GiB usados por otros agentes durante la medición), `rustc`/`cargo`
1.99.0, Linux 7.3.6. Carga media al inicio `23.83 23.80 24.72` y al final
`23.08 30.94 29.99`: los tiempos son de un host muy cargado y solo valen
como comparación interna del protocolo, no como cifras absolutas
extrapolables.

## Resultados: frío vs caliente (completo, 719 tests)

| Repetición | Compilación (s) | Ejecución (s) | Total (s) | Tests superados | Fallos |
|---|---:|---:|---:|---:|---:|
| Frío (target vacío, 1 pasada) | 111,7 | 71,8 | 183,5 | 719 | 0 |
| Caliente 1 | 37,5 | 43,8 | 81,3 | 718 | 1 (ver «Inestabilidad») |
| Caliente 2 | 39,7 | 54,6 | 94,3 | 718 | 1 (ver «Inestabilidad») |
| Caliente 3 | 46,6 | 61,4 | 108,0 | 719 | 0 |
| Cross-check `cargo test` canónico | (incluida) | (incluido) | 103,2 | 719 | 0 |

Datos para leer la tabla sin mezclar conceptos:

- **Compilación en caliente ≠ solo frescura.** Las 3 repeticiones marcan
  357 unidades frescas y exactamente 46 reconstruidas: todos los targets del
  paquete `hodei-boards` (lib, binario y sus 44 tests de integración).
  Causa: `crates/hodei-boards/build.rs:72` declara
  `rerun-if-changed=<raíz del worktree>` para incrustar la identidad Git, y
  el runner escribe sus logs dentro del árbol entre compilaciones; el
  script se reejecuta y arrastra al crate superior. Es un artefacto
  declarado del protocolo (reproducible tal cual), no un coste de cargo en
  repos limpios: sin escrituras en el árbol, esa fase debería acercarse a
  la frescura pura. Queda como hallazgo: cualquier validación con árbol
  sucio paga reconstruir el crate superior.
- **Ejecución** en caliente: 43,8 / 54,6 / 61,4 s (mediana 54,6 s) bajo la
  carga declarada. El frío ejecutó en 71,8 s con el sistema pagando además
  la presión de la compilación recién terminada.
- **Cobertura del conteo:** cargo reporta 55 líneas `test result` (50
  binarios + 5 grupos doc-test con 0 tests); la ejecución directa suma los
  mismos 719 superados. El cross-check canónico dio 719/719 PASS.

## Selección por impacto: completo vs seleccionado

Regla del selector (`select_for_paths` en el runner): los paquetes tocados
por el delta se ejecutan completos; los dependientes directos (aristas
`path` del workspace) solo su binario unitario de librería; y un conjunto
crítico incondicional corre siempre — autoprueba del oráculo fijado
(`run_compat.py self-test`, PASS con exit 0 en ambas demos), contratos de
compatibilidad del núcleo (12 tests) e identidad de build (8 tests).

| Delta | Tests ejecutados | Ejecución (s) | % tests vs completo | % tiempo ej. vs caliente* |
|---|---:|---:|---:|---:|
| Completo (caliente, mediana) | 719 | 54,6 | 100 % | 100 % |
| Demo A: diff real `HEAD~1..HEAD` (solo docs) | 20 (0 seleccionados + 20 críticos) | 8,7 | 2,8 % | 16,0 % |
| Demo B: cambio confinado declarado en `hodei-boards-store` | 90 (70 seleccionados + 20 críticos) | 7,4 | 12,5 % | 13,5 % |

*Contra la mediana de ejecución en caliente (54,6 s). La selección se midió
en caliente sobre binarios ya compilados (target `caliente/` precalentado):
el tiempo es de ejecución, no de compilación. Si el delta tocara código, la
selección real pagaría además la compilación del paquete tocado (y, por el
hallazgo de `build.rs`, posiblemente la del crate superior).

**Equivalencia de protección (declarada, no sobredeclarada).** Lo que la
selección conserva en ambas demos: el oráculo de compatibilidad fijado, los
contratos `compat` del núcleo y la identidad de build — ejecutados de
verdad, con PASS. Lo que no conserva: el resto de la suite (699 tests en la
demo A, 629 en la B, no ejecutados). La equivalencia reclamada es, por
tanto, «garantías críticas + área tocada», nunca «suite completa». El
ahorro orientativo del ~40 % solo tendría sentido contra una protección
equivalente; aquí la reducción de tiempo de ejecución medida (84–86 % en
las demos) compra exactamente esa equivalencia acotada, y ni un test más.
No se impone ninguna cuota: si se exigiera equivalencia de suite completa,
el ahorro demostrado sería cero (habría que ejecutar los 719).

## Inestabilidad observada (no oculta)

`concurrent_edits_never_lose_successful_updates`
(`crates/hodei-boards/tests/task_mutations.rs:625`) falló en las
repeticiones calientes 1 y 2 de la ejecución directa (718+1 en ambas) y no
en el frío, la caliente 3 ni el cross-check canónico de cargo (719/719).
La sonda posterior — el mismo binario, solo ese test, `--test-threads=1`,
cinco corridas — dio 4 PASS y 1 FAIL. El mensaje del fallo es «Task 1 not
found» cuando el test esperaba el error de contención de lock: un proceso
perdedor leyó el directorio mientras el ganador renombraba atómicamente la
tarea, y la ventana de carrera se ensancha con la carga (media ~24–31
durante la medición). Es un flake dependiente de carga del propio test de
producto, independiente del método (también falla aislado) y ajeno a la
selección (la demo B ni siquiera lo incluye). Queda registrado como gap
demostrado: la invariancia 719/719 del baseline no se sostiene bajo carga
en este host; el cross-check canónico pasó en verde.

## Límites y NOT_RUN

- **Feature `hosted-postgres` no medida:** sin la feature, su contrato
  compila vacío (0 tests) en frío, caliente y selección por igual. Medirla
  exigiría un PostgreSQL temporal (fuera del alcance de coste de comando
  de esta tarea); se declara, no se marca PASS.
- **Selección en caliente precompilada:** los tiempos de selección son de
  ejecución sobre el target `caliente/` ya construido; no incluyen la
  recompilación que un delta real pagaría (ver hallazgo de `build.rs`).
- **Un solo host, muy cargado y con otros agentes:** las cifras absolutas
  no son extrapolables a CI ni a un host libre; lo reproducible es el
  protocolo y las razones entre fases dentro de la misma corrida.
- **Delta B declarado, no aplicado:** el selector consume rutas, no
  contenidos, así que la demo B no exigió tocar código de producto
  (ningún cambio de producto en esta tarea; no se borró ningún test).

## Veredicto por criterio de aceptación

1. **Baseline reproducible frío/caliente con recursos y revisión** —
   cumplido: protocolo fijado en el runner versionado, revisión `c28fa3a`
   y recursos observables en `receipt.json`; frío 111,7 s de compilación +
   71,8 s de ejecución, caliente ×3 registrado con su inestabilidad real.
2. **Selección por impacto con garantías críticas y oráculo independiente**
   — demostrado en dos demos: oráculo fijado, contratos `compat` e
   identidad de build ejecutados siempre; área tocada completa.
3. **Tiempo y cobertura por separado** — las tablas anteriores nunca suman
   compilación con ejecución ni tests con segundos.
4. **Sin cuota ni ahorro no medido** — ningún porcentaje se presenta como
   objetivo ni como equivalencia completa; el ~40 % orientativo queda
   sustituido por las razones medidas y su alcance exacto.

## Reproducir

```sh
rm -rf <workspace>/lab/tmp-hdb49/frio <workspace>/lab/tmp-hdb49/caliente
python3 compat/runner/hdb49_receipt.py --tmp-base <workspace>/lab/tmp-hdb49
```

El runner se niega a medir si los targets no están vacíos (un «frío» de
mentira sería peor que ningún dato) y sobrescribe este recibo con el nuevo
resultado.
