# HDB-271 — Procedencia verificable de los parches locales de Cargo

Base: `5cf71ba` en la rama `task/hdb-271`. Registro de lo ejecutado sobre el
anclaje `[patch.crates-io]` de `Cargo.toml` (líneas 22-36 antes del cambio).
No se localizó ningún `03-vendor.patch` de auditoría en el repo (búsqueda por
nombre sin resultados); se trabajó desde el anclaje y la descripción de la
tarea, sin inventar ese fichero.

## 1. Inventario de overrides (antes del cambio)

Versión de origen = `version` en `vendor/<crate>/Cargo.toml.orig`.
Declarada = `version` en `vendor/<crate>/Cargo.toml` (el que lee Cargo).
Resuelta = entrada en `Cargo.lock` antes del cambio. «Código» compara
`vendor/<crate>/src` contra el `src` extraído del registro en la caché local
(`diff -rq`, sin diferencias salvo nota).

| Override | Origen | Declarada | Resuelta (lock) | Licencia | Diferencias reales |
| --- | --- | --- | --- | --- | --- |
| `unicode-width` | 0.2.3 | **0.2.0** | 0.2.0, sin `source`/`checksum` (path) | MIT OR Apache-2.0 | Manifiesto: versión rebajada 0.2.3 → 0.2.0 a propósito para satisfacer el pin `=0.2.0` de ratatui 0.29, más la normalización automática de Cargo. Código: idéntico al registro 0.2.3 (`diff -rq` vacío). Metadato declarado ≠ código distribuido. |
| `fallible-iterator` | 0.3.0 | 0.3.0 | 0.3.0, sin `source`/`checksum` (path) | MIT/Apache-2.0 | Solo normalización de Cargo. Código idéntico al registro 0.3.0 antes del ajuste de vendor (§2). |
| `fallible-streaming-iterator` | 0.1.9 | 0.1.9 | 0.1.9, sin `source`/`checksum` (path) | MIT/Apache-2.0 | Solo normalización de Cargo. Código idéntico al registro 0.1.9. |
| `hashlink` | 0.10.0 | 0.10.0 | 0.10.0, sin `source`/`checksum` (path) | MIT OR Apache-2.0 | Solo normalización de Cargo. Código idéntico al registro 0.10.0. |
| `unicode-bidi` | 0.3.18 | 0.3.18 | 0.3.18, sin `source`/`checksum` (path) | MIT OR Apache-2.0 | Solo normalización de Cargo. Código idéntico al registro 0.3.18. |

Los cuatro overrides restantes declaran la misma versión que distribuyen;
su procedencia es verificable por `diff` contra el registro, aunque el lock
no lleva checksum por ser dependencias `path`. Solo `unicode-width`
falseaba la versión.

## 2. Ajuste de vendor (commit separado)

Commit `0daa3ae` («fix(vendor): sustituye max_value obsoleto por MAX en
fallible-iterator (HDB-271)»), solo `vendor/fallible-iterator/src/lib.rs`:

- Línea 2576 y línea 2782: `usize::max_value()` → `usize::MAX`
  (constante asociada estable desde Rust 1.43; mismo valor, sin cambio de
  comportamiento). Este ajuste queda registrado separado del cambio de
  resolución (§3) y no toca `Cargo.lock`.

## 3. Cambio de resolución (unicode-width)

- Retirado el parche `unicode-width = { path = "vendor/unicode-width" }` de
  `[patch.crates-io]`, eliminado el directorio `vendor/unicode-width/` y
  sustituido el comentario por la explicación de la procedencia. ratatui
  0.29.0 fija `unicode-width = "=0.2.0"` (verificado en su `Cargo.toml` del
  registro), y la caché local contiene el `.crate` real 0.2.0, así que la
  resolución compatible existe sin red.
- `Cargo.lock`: cambio explícito y mínimo, único efecto de
  `cargo update --offline -p unicode-width` — la entrada 0.2.0 gana
  `source = "registry+https://github.com/rust-lang/crates.io-index"` y
  `checksum = "1fc81956842c57dac11422a97c3b8195a1ff727f06e85c84ed2e8aa277c9a0fd"`.
  La versión resuelta no cambia (0.2.0); ahora declarado = resuelto =
  distribuido, con checksum verificable. Ningún otro paquete del lock se
  movió («33 unchanged dependencies behind latest»).
- Estado posterior: declarado = origen = resuelto = 0.2.0 del registro para
  `unicode-width`; los demás overrides quedan como en §1.

## 4. Comandos y resultados (antes → después)

Entorno: cargo/rustc 1.99.0, siempre `--locked --offline` salvo el
`cargo update --offline -p unicode-width` declarado en §3.

| Comprobación | Antes | Después |
| --- | --- | --- |
| `cargo build --locked --offline` | PASS con 2 avisos `max_value` (`vendor/fallible-iterator/src/lib.rs:2576` y `:2782`) | PASS, 0 avisos `max_value` |
| `cargo test --locked --offline -p hodei-boards --lib tui` | PASS (25 passed) | PASS (25 passed, idéntico) |
| `cargo test --locked --offline --no-fail-fast` | — (no ejecutado antes) | 1545 passed, 2 failed (ver abajo) |

Extracto «antes» en `build-before-maxvalue.txt`. Los demás avisos del build
(deprecaciones ajenas, imports sin usar) existían antes y no se han tocado:
fuera de alcance.

### Fallos de la suite completa: preexistentes, no regresión

- `decision_edit_rewrites_a_flow_style_header_as_block_entries` y
  `generated_typescript_client_matches_the_generator` fallan igual sobre la
  base (`5cf71ba` + ajuste de vendor) con el candidato retirado vía
  `git stash`: verificados como preexistentes en la base, ajenos a este
  cambio (ningún código de producto modificado).
- En la primera pasada completa apareció además
  `socket::burst_of_notices_groups_into_one_batch` (agrupación temporal de
  avisos del daemon); aislado pasa (1 passed). Clasificado como flaky por
  carga paralela, no reproducido en la pasada `--no-fail-fast`.

## 5. Comparación de ancho/truncado/foco (CJK, acentos, emojis)

Superficie real: ningún crate del producto depende directamente de
`unicode-width`; lo consume ratatui 0.29 (render, truncado y foco TUI).
Método: tres sondas offline en `/tmp/hdb271/probe-*` (mismo `main.rs`) sobre
(a) la copia vendorizada 0.2.3-declarada-0.2.0, (b) registro `=0.2.0`,
(c) registro `=0.2.3`. Artefactos en esta carpeta:

- Corpus (`width-corpus-*.txt`): 15 entradas — CJK, hangul, acentos
  precompuestos, combinantes, emoji simple/ZWJ/familia/bandera/tono de
  piel/teclado, texto completo mixto, fullwidth, tabulador/salto de línea.
  **Idéntico byte a byte** entre vendorizado-0.2.3, registro 0.2.0 y
  registro 0.2.3 (`diff` vacío; vendorizado ≡ registro 0.2.3).
- Por carácter (1 112 064 escalares, `width-perchar-diff-summary.txt`):
  1487 puntos con distinto ancho entre 0.2.0 (Unicode 15) y 0.2.3
  (Unicode 16): 1345 pasan de 1 a 2 (caracteres nuevos en Unicode 16,
  p. ej. hexagramas U+4DC0-4DFF y emojis U+1F6D8+), 136 de 1 a 0, 4 de 0 a 1
  y 2 de 2 a 0. Bloques sin diferencias: CJK (U+4E00-9FFF), hangul,
  acentos latinos (U+00C0-024F), combinantes (U+0300-036F) y fullwidth.
- Tests TUI del repo (superficie de truncado/foco/resize): 25/25 antes y
  25/25 después, sin diferencias.

Conclusión: cambiar la versión efectiva a la real 0.2.0 no altera CJK,
acentos ni emojis comunes; solo cambian 1.487 escalares, concentrados en
puntos nuevos de Unicode 16. Sin regresión en la superficie TUI del
producto; no se mantiene el override.

### Control negativo

Entrada con ancho conocido, tras el cambio (registro 0.2.0):
`你好` → `Some(2)` por carácter (CJK = 2) y `e\u{301}` → combinante
`Some(0)`; idéntico antes y después. Si la versión efectiva quedara mal
resuelta, este control devolvería 1 o la sonda no compilaría contra el pin.

## 6. Ejecutado / bloqueado / omitido

- Ejecutado: inventario §1 (diffs contra registro), build antes/después sin
  avisos `max_value`, sondas de ancho (corpus + por carácter), tests TUI
  antes/después, suite completa `--no-fail-fast`, verificación de
  preexistencia de los 2 fallos sobre la base.
- Bloqueado: nada. No se necesitó red (la caché local ya contiene
  `unicode-width-0.2.0.crate`); no se intentó ninguna resolución online.
- Omitido: el parche `03-vendor.patch` citado en la tarea no está en el
  repo (§preámbulo). La revisión independiente queda para el supervisor al
  integrar (DoD #2); el trabajo previo ajeno en `main` no se ha tocado.

## Riesgos

- Una máquina sin el `.crate` 0.2.0 en caché necesitará descargarlo en el
  primer build (comportamiento normal de Cargo; ratatui ya exige red o
  caché para sus propios `.crate`). Los demás parches de vendor se conservan
  por esa misma razón original.
- De los 1.112.064 escalares, 1.487 cambian de ancho entre el código
  vendorizado 0.2.3 y el registro 0.2.0 (1.345 de 1 a 2, 136 de 1 a 0,
  4 de 0 a 1 y 2 de 2 a 0), concentrados en puntos nuevos de Unicode 16
  (emojis recientes, hexagramas); los bloques comunes no difieren. Es el
  comportamiento que el pin de ratatui siempre declaró.
