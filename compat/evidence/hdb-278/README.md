# HDB-278 — Licencias de crates por destino (KUBE-04)

Base: `869b8f0` (main) en la rama `task/hdb-278`; ronda de corrección tras
revisión independiente. Control ejecutable: `scripts/license_control.py`,
tests en `scripts/test_license_control.py` (22 tests). Este directorio
conserva los textos externos atribuidos (`texts/` con `provenance.json`),
el inventario completo (`inventory.json`), la salida sobre el repo real
(`run-report.txt`) y la del control negativo en copia temporal
(`negative-report.txt`). Parte del inventario de vendor de HDB-271.

**Resultado tras la corrección: PASS completo** (exit 0, AC1 y AC2 PASS,
sin red en tiempo de ejecución del control: los textos atribuidos viven
en el repo).

## 1. Alcance «enviado» y método

El control cruza `Cargo.lock` con el grafo de resolución de
`cargo metadata --locked --offline --filter-platform <target>` por
destino y valida por componente: expresión SPDX válida (normalizada),
elección OR registrada, texto que la cubre y procedencia completa.

- **Destino/target cubierto:** `x86_64-unknown-linux-gnu` (host).
  Otros targets quedan **omitidos y declarados**: el grafo sin filtrar
  no resuelve sin red (`error: failed to download etcetera v0.8.0 ...
  --offline was specified`). Los 59 paquetes del lock inalcanzables en
  el host figuran en `omitted_other_target` de `inventory.json`.
- **Destinos (features del binario `hodei-boards`):** `default`
  (196 enviados), `hosted-postgres` (253), `fabric-wire` (210) y
  `all-features` (265, superconjunto verificado). «Enviado» =
  cierre normal desde `hodei-boards`.
- **Aristas cruzadas:** `normal`, `build` y `dev`: 265 enviados,
  41 solo-build y 2 solo-dev. Un hueco en cualquiera bloquea.
- **Elección OR:** primera rama (left-first). La barra heredada
  (`MIT/Apache-2.0`, `Apache-2.0 / MIT`; 17 paquetes) se normaliza a
  `OR`. Hay 21 expresiones SPDX distintas en el grafo host.
- **Texto raíz:** ficheros `LICENSE*`/`COPYING` en el directorio del
  paquete (el `COPYRIGHT` solo es aviso y nunca cubre), por token de
  nombre o genérico consumido. Los miembros workspace se cubren con
  el `LICENSE` raíz del repo cuando su expresión coincide con
  `[workspace.package] license`.

## 2. Textos externos atribuidos (mecanismo real de desbloqueo)

Los `.crate` de registro no siempre traen fichero de licencia, así que
el control admite textos externos **guardados en el repo** en
`compat/evidence/hdb-278/texts/`, gobernados por `texts/provenance.json`.
Cada registro lleva: crate, **versión exacta del lock**, rama SPDX
elegida, fichero relativo dentro de `texts/`, **sha256 del contenido**
y fuente completa (`local-checkout` con repo+commit+path, o `url` con
url+ref fijada). El control valida el registro completo, que la
versión coincide con `Cargo.lock`, que la rama es la elegida y que el
sha256 coincide con el fichero; cualquier registro incompleto,
ambiguo o manipulado bloquea (`missing-text`). Nunca se acepta el
`LICENSE` de otro componente como si fuera del evaluado: cada entrada
exige su propio crate+versión+rama.

| Crate | Versión (lock) | Rama | Texto en repo | Fuente |
| --- | --- | --- | --- | --- |
| `hodei-authz` | 0.1.2 | MIT | `texts/hodei-authz-0.1.2/LICENSE-MIT` | Checkout `hodei-authz` @ `4e46eb7fac3b4b004a0e6c640d07fec0b1df69bc`, path `LICENSE-MIT` |
| `hodei-authz-axum` | 0.2.1 | MIT | `texts/hodei-authz-axum-0.2.1/LICENSE-MIT` | Mismo checkout y commit |
| `hodei-derive` | 0.1.0 | MIT | `texts/hodei-derive-0.1.0/LICENSE-MIT` | Mismo checkout y commit |
| `hodei-hrn` | 0.2.1 | MIT | `texts/hodei-hrn-0.2.1/LICENSE-MIT` | Checkout `hodei-security-contracts` @ `56c5ef31fac1b90b09d64d2c4a6968a0f3327aea`, path `LICENSE-MIT` |
| `cedar-policy` | 4.16.0 | Apache-2.0 | `texts/cedar-policy-4.16.0/LICENSE` | `https://raw.githubusercontent.com/cedar-policy/cedar/0fec026978317f36d5f996bbfac0cc80defe5f0b/LICENSE` (ref = commit fijado) |
| `cedar-policy-core` | 4.16.0 | Apache-2.0 | `texts/cedar-policy-core-4.16.0/LICENSE` | Misma URL y ref |
| `cedar-policy-formatter` | 4.16.0 | Apache-2.0 | `texts/cedar-policy-formatter-4.16.0/LICENSE` | Misma URL y ref |

Sha256: MIT `223ec330…3a3c94d` (los cuatro textos hodei*, misma licencia
del mismo titular); Apache-2.0 `09e8a9bc…5f1130b` (los tres cedar, copia
verbatim por crate).

Notas de atribución verificadas en esta ronda:

- Las versiones del workspace hermano `hodei-authz` (0.1.2 / 0.2.1 /
  0.1.0) y de `hodei-hrn` (0.2.1 en `hodei-security-contracts`) coinciden
  con el lock, y su `license` workspace es `MIT OR Apache-2.0`, la misma
  rama declarada en el lock; la rama elegida es MIT, cubierta por el
  `LICENSE-MIT` propio del proyecto (titular: Ruben Dario Cabrera Garcia),
  no por un texto genérico ajeno.
- **Deriva post-publicación en `hodei-authz`:** el `src/` del checkout
  difiere del registro 0.1.2 en un solo fichero (`src/hrn_mapper.rs`,
  +16 líneas: rechazo fail-closed de variantes PascalCase ambiguas). Es
  deriva posterior a la publicación del `.crate`; la licencia MIT se
  otorga sobre el crate publicado y la rama MIT declarada en el lock no
  cambió, así que el texto MIT del proyecto cubre exactamente esa rama.
  En `hodei-authz-axum`, `hodei-derive` y `hodei-hrn` el `src/` es
  idéntico al registro.
- **Cedar:** `cedar-policy` 4.16.0 declara `Apache-2.0` en el lock y los
  tres crates comparten el mismo commit fuente en
  `.cargo_vcs_info.json` (`0fec0269…`, monorepo `cedar-policy/cedar`),
  del que se obtuvo el `LICENSE` raíz (10 142 bytes) por la red
  disponible en la ronda de corrección. La red solo se usó para obtener
  el texto; el control en ejecución no necesita red (offline, textos en
  el repo).

Las 5 ausencias workspace restantes (crates `hodei-boards*`) se cubren
con el `LICENSE` raíz de este repo, sin textos externos.

## 3. Vendor (de HDB-271)

Los cuatro parches `[patch.crates-io]` están atribuidos por comparación
de `src/` contra el original del registro en la caché local:
`fallible-iterator` con la normalización documentada de HDB-271
(`usize::max_value()` → `usize::MAX`) y los otros tres idénticos. Las
licencias declaradas coinciden con `Cargo.toml.orig`. Cualquier
diferencia adicional bloquea como `vendor-unattributed` (cubierto por
test); la semántica de bloqueo ante desconocidos/vendor no cambió.

## 4. Comandos y resultados

Entorno: cargo/rustc 1.99.0, control siempre `--locked --offline`. Sin secretos.

| Comprobación | Resultado |
| --- | --- |
| `python3 scripts/test_license_control.py` (22 tests: SPDX/elección, cobertura, desconocido, vendor, texto externo positivo y registros incompletos bloqueantes) | PASS (22 OK) |
| `python3 scripts/license_control.py --repo-root .` sobre el repo real | **PASS (exit 0)**: 0 bloqueados, 7 textos externos registrados; AC1 PASS, AC2 PASS. Salida en `run-report.txt`. |
| Control negativo en copia temporal (`git archive HEAD`, retirado `texts/hodei-hrn-0.2.1/LICENSE-MIT`) | **FAIL (exit 1)** bloqueando exactamente `hodei-hrn` (`missing-text`). Salida en `negative-report.txt`. |
| `--target` distinto del host | No ejecutado: grafo sin filtrar no resoluble offline (§1); omitido declarado, no PASS. |

Por criterio: **AC1 PASS** (todo componente enviado tiene SPDX, elección
OR, texto —raíz, workspace o externo atribuido— y procedencia) y **AC2
PASS** (ningún desconocido: los 308 del grafo host están en el lock y
los 59 restantes están declarados por target; ningún vendor sin atribuir).

## 5. Ejecutado / bloqueado / omitido

- Ejecutado: cruce lock↔grafos por destino/features y aristas
  normal/build/dev, validación SPDX con elección OR, cobertura raíz +
  workspace + externa atribuida con sha256, atribución vendor,
  inventario JSON completo, positivo por tests y negativo temporal.
- Bloqueado: nada en el target host cubierto.
- Omitido: targets distintos de `x86_64-unknown-linux-gnu` (59 paquetes
  del lock en el inventario); equivalencia legal del contenido más allá
  de presencia/procedencia/sha256; cableado a PipelineK (fuera de alcance).

## Riesgos

- Los textos externos dependen de la procedencia registrada: si un
  checkout hermano avanza, el commit fijado en `provenance.json` sigue
  anclando la fuente exacta de cada copia.
- Una máquina sin los `.crate` en caché necesitará descargarlos para
  el grafo; eso no afecta a los textos externos, ya en el repo.
