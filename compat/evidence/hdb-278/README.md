# HDB-278 — Licencias de crates por destino (KUBE-04)

Base: `869b8f0` (main) en la rama `task/hdb-278`. Control ejecutable:
`scripts/license_control.py`, con tests en `scripts/test_license_control.py`.
Este directorio conserva el inventario completo (`inventory.json`), la
salida del control sobre el repo real (`run-report.txt`) y la del control
negativo en copia temporal (`negative-report.txt`). Parte del inventario
de vendor de HDB-271 (`compat/evidence/hdb-271/README.md`).

## 1. Alcance «enviado» y método

El control cruza `Cargo.lock` con el grafo de resolución de
`cargo metadata --locked --offline --filter-platform <target>` por
destino y valida por componente: expresión SPDX válida (normalizada),
elección OR registrada, texto raíz que la cubre y procedencia.

- **Destino/target cubierto:** `x86_64-unknown-linux-gnu` (host).
  Otros targets quedan **omitidos y declarados**: el grafo sin filtrar
  no resuelve sin red (`error: failed to download etcetera v0.8.0 ...
  --offline was specified`). Los 59 paquetes del lock inalcanzables en
  el host figuran en `omitted_other_target` de `inventory.json`
  (p. ej. `etcetera`, `crossterm_winapi`, `js-sys`); no se dan por
  válidos.
- **Destinos (features del binario `hodei-boards`):** `default`
  (196 enviados), `hosted-postgres` (253), `fabric-wire` (210) y
  `all-features` (265, superconjunto verificado). «Enviado» =
  cierre normal (aristas `normal`) desde `hodei-boards`.
- **Aristas cruzadas:** `normal`, `build` y `dev` (contextos BFS
  `max(contexto, arista)`): 265 enviados, 41 solo-build
  (`cc`, `cfg_aliases`, …) y 2 solo-dev (`autocfg`, `version_check`).
  Un hueco en cualquiera de los tres grafos bloquea el control.
- **Elección OR:** primera rama (`left-first`): `OR` elige la
  izquierda, `AND` exige ambas ramas, `WITH` anota la excepción.
  La barra heredada (`MIT/Apache-2.0`, `Apache-2.0 / MIT`; 17 paquetes)
  se normaliza a `OR`. Hay 21 expresiones SPDX distintas en el grafo
  host, todas parseadas sin error.
- **Texto:** ficheros raíz `LICENSE*`/`COPYING` (el `COPYRIGHT` solo
  es aviso y nunca cubre). Cobertura por token de nombre (`MIT`,
  `APACHE`, `UNICODE`, `BOOST` para BSL-1.0, `BSD`, `UNLICENSE`,
  `ZLIB`) o consumo de un fichero genérico. Es un control de presencia
  y procedencia por nombre de fichero, no una auditoría legal del
  contenido. Procedencia: `source`+`checksum` del lock (registro),
  ruta vendor atribuida o `LICENSE` raíz del repo (workspace).

## 2. Las doce ausencias de texto raíz

| Componente | Versión | SPDX | Desenlace |
| --- | --- | --- | --- |
| `hodei-boards`, `-backlog`, `-core`, `-fs`, `-store` | 0.1.0 | `MIT` | **Resueltas.** Texto real: `LICENSE` raíz del repo (MIT, 2026 Rubentxu), igual a `[workspace.package] license`. Procedencia workspace registrada por componente. |
| `cedar-policy`, `cedar-policy-core`, `cedar-policy-formatter` | 4.16.0 | `Apache-2.0` | **Bloqueadas.** Sin ningún fichero de licencia en el `.crate` (`tar -tzf` sin coincidencias) ni en el directorio extraído de la caché. |
| `hodei-authz` 0.1.2, `hodei-authz-axum` 0.2.1, `hodei-derive` 0.1.0, `hodei-hrn` 0.2.1 | — | `MIT OR Apache-2.0` (elección `MIT`) | **Bloqueadas.** Igual que las anteriores: el `.crate` publicado no trae textos y no hay checkout fuente en esta máquina. |

No se ha inventado ningún texto ni se ha descargado nada: sin texto
real en la caché local, las siete quedan como bloqueo declarado del
lote. Desbloqueo futuro: obtener el texto verbatim de la fuente fijada
por versión (checksum del lock) y dejarlo en el repo con su
procedencia; el control pasará entonces sin cambios.

## 3. Vendor (de HDB-271)

Los cuatro parches `[patch.crates-io]` están atribuidos por comparación
de `src/` contra el original del registro en la caché local:

| Parche | Estado |
| --- | --- |
| `fallible-iterator` 0.3.0 | Atribuido con la normalización documentada de HDB-271 (`usize::max_value()` → `usize::MAX`) |
| `fallible-streaming-iterator` 0.1.9 | Idéntico |
| `hashlink` 0.10.0 | Idéntico |
| `unicode-bidi` 0.3.18 | Idéntico |

Las licencias declaradas en vendor coinciden con `Cargo.toml.orig` en
los cuatro casos. Cualquier diferencia adicional bloquea como
`vendor-unattributed` (cubierto por test).

## 4. Comandos y resultados

Entorno: cargo/rustc 1.99.0, siempre `--locked --offline`. Sin secretos.

| Comprobación | Resultado |
| --- | --- |
| `python3 scripts/test_license_control.py` (15 tests: SPDX/elección, cobertura, desconocido, vendor) | PASS (15 OK) |
| `python3 scripts/license_control.py --repo-root .` sobre el repo real | **FAIL (exit 1)**: 7 bloqueados `missing-text`, todos enviados; AC1 FAIL, AC2 PASS. Salida en `run-report.txt`. |
| Control negativo en copia temporal (`git archive HEAD`, retirado `vendor/hashlink/LICENSE-MIT`) | **FAIL (exit 1) y bloquea `hashlink`** además de los 7 previos. Salida en `negative-report.txt`. |
| `python3 scripts/license_control.py --target <otro>` | No ejecutado: el grafo sin filtrar no resuelve offline (ver §1); queda omitido, no PASS. |

El resultado positivo del control (exit 0) se demuestra en la suite de
tests sobre fixtures completos; sobre el repo real el control bloquea
honestamente hasta resolver las siete ausencias de registro.

Por criterio de aceptación: **AC1 FAIL** (7 componentes enviados sin
texto raíz en su `.crate`), **AC2 PASS** (ningún componente desconocido
—los 308 del grafo host existen en el lock y los 59 restantes están
declarados como omitidos por target— y ningún vendor sin atribuir).

## 5. Ejecutado / bloqueado / omitido

- Ejecutado: cruce lock↔grafos por destino/features y aristas
  normal/build/dev, validación SPDX con elección OR, cobertura de
  textos raíz, atribución de los 4 vendor, inventario JSON completo,
  positivo por tests y negativo por copia temporal.
- Bloqueado: 7 componentes de registro sin texto (§2); el lote no debe
  enviarse hasta resolverlos con texto y procedencia reales.
- Omitido: targets distintos de `x86_64-unknown-linux-gnu` (59 paquetes
  del lock listados en el inventario); equivalencia legal de los textos
  (el control es por presencia/procedencia, no por contenido).

## Riesgos

- Una máquina sin los `.crate` en caché necesitará descargarlos; para
  los 7 bloqueados ni siquiera eso trae el texto (ausente del `.crate`),
  así que el bloqueo es independiente del entorno.
- El control no se ha cableado a PipelineK en esta tarea; queda como
  comando reproducible comprometido para que el lote R8 lo invoque.
