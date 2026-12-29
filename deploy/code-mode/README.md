# Ejecutor local de Code Mode: paquete offline (KUBE-27, HDB-282)

Este directorio es la declaración distribuible y comprobable del
ejecutor local de Code Mode de Hodei Boards: imagen Python fijada
por digest, licencias registradas, requisitos de Podman rootless,
comprobación de entorno y paquete offline. La implementación vive
en `crates/hodei-boards/src/code_mode.rs` (`PodmanExecutor`); los
tests de Rust cruzan estas constantes con `manifest.json`, así que
una deriva entre ambos rompe la suite.

## Qué queda fijado

| Dato | Valor |
| --- | --- |
| Imagen | `docker.io/library/python:3.12-slim@sha256:d348349087e79cfc52b4a3eda389c62ff9cee8f71f01cafb9e0f4e3e7eb70c14` |
| Digest | `sha256:d348…70c14` (digest de manifiesto/lista que reporta `podman images --digests`; portable entre arquitecturas) |
| Python dentro de la imagen | 3.12.16 (`python3 --version` por digest) |
| Base | Debian GNU/Linux 13 (trixie), variante slim |
| Podman mínimo | 4.0.0, en modo rootless (`Security.Rootless=true`) |
| Descarga en tiempo de comprobación/ejecución | Nunca (`--pull=never`); la imagen debe existir ya en local con el digest verificado |

La verificación acepta el pin si aparece en los `RepoDigests` o en
el `Digest` de `podman image inspect` de la imagen local (tras un
`pull` por etiqueta, Podman registra el digest de lista y el del
manifiesto por arquitectura; ambos verifican). Una referencia sin
digest (solo etiqueta) nunca verifica: el ejecutor informa
`image_unpinned` y no ejecuta nada.

## Licencias (sin textos inventados)

El paquete **registra** las licencias; no copia textos que ya
viajan dentro de la imagen, porque perderían trazabilidad frente
al digest. Al redistribuir un tarball de imagen, los textos viajan
en las capas y no deben eliminarse.

| Componente | SPDX | Dónde está el texto |
| --- | --- | --- |
| CPython 3.12.16 y stdlib | `PSF-2.0` | `/usr/local/lib/python3.12/LICENSE.txt` dentro de la imagen |
| Sistema base Debian 13 | `LicenseRef-Debian-PerPackage` (no hay una única licencia) | `/usr/share/doc/<paquete>/copyright` por paquete, dentro de la imagen |
| Código propio (prelude y recetas) | `MIT` | `LICENSE` del repositorio |

## Requisitos Podman rootless

- Binario `podman` en el `PATH` (versión ≥ 4.0.0).
- Podman rootless: `podman info --format '{{.Host.Security.Rootless}}'`
  debe dar `true`. Un Podman rootful se informa como no soportado
  (`not_rootless`); el ejecutor falla cerrado.
- La imagen fijada presente en el almacén local
  (`podman image exists <referencia-por-digest>`).
- Sin red en ningún paso de comprobación ni de ejecución
  (`--network=none` en cada contenedor).

## Paquete offline y transferencia sin red

El paquete son estos ficheros (`manifest.json`, `check.py`,
`recipe.py`, `input.synthetic.json`, esta guía). La imagen se
transfiere una vez, fuera del destino:

```sh
# Máquina con red, una sola vez:
podman pull docker.io/library/python:3.12-slim@sha256:d348349087e79cfc52b4a3eda389c62ff9cee8f71f01cafb9e0f4e3e7eb70c14
podman save --format oci-archive -o python-3.12-slim.tar \
  docker.io/library/python:3.12-slim@sha256:d348349087e79cfc52b4a3eda389c62ff9cee8f71f01cafb9e0f4e3e7eb70c14

# Máquina destino (sin red): cargar y verificar antes de ejecutar.
podman load -i python-3.12-slim.tar
python3 deploy/code-mode/check.py --json
```

Si la comprobación pasa, la imagen local es la fijada por digest;
si no, el comando sale con código 1 y los motivos estables
(`podman_missing`, `podman_version_unknown`, `podman_too_old`,
`not_rootless`, `rootless_unknown`, `image_missing`,
`image_unpinned`, `image_digest_mismatch`) sin ejecutar la receta
en el host ni anunciar soporte.

## Comandos reproducibles (sin secretos)

```sh
# Comprobación de entorno (solo sondea; no ejecuta recetas):
python3 deploy/code-mode/check.py
python3 deploy/code-mode/check.py --json

# Recibo acotado: receta sintética en contenedor fijado, con
# límites declarados, hash de salida esperado y limpieza
# verificada por etiqueta de sesión; incluye sondas negativas:
python3 deploy/code-mode/check.py --run-receipt --negative-probes \
  --receipt compat/evidence/hdb-282/receipt.json

# Pruebas del comprobador (podman falso con registro de llamadas):
python3 -m unittest discover -s deploy/code-mode -p 'test_*.py'

# Pruebas Rust del pin y del entorno (sin podman real salvo la
# suite code_mode, que ejecuta contenedores si el entorno verifica):
cargo test --offline -p hodei-boards --lib code_mode
cargo test --offline -p hodei-boards --test code_mode_environment
cargo test --offline -p hodei-boards --test code_mode
```

Resultado positivo: `ready: true`, recibo `verdict: PASS` con
`outputSha256` igual al esperado, `calls: 1` y
`leftoverContainers: 0`. Resultado negativo (runtime ausente o
digest distinto): salida 1, `ready: false`, motivos estables y
`runPerformed: false`; el registro del podman falso en los tests
demuestra que nunca se emite un `podman run` de receta.

## Límites y limpieza de la receta del recibo

La receta sintética (`recipe.py` + `input.synthetic.json`) corre
con los mismos límites que `SandboxLimits::default()` y el mismo
endurecimiento que `PodmanExecutor`: sin red, rootfs de solo
lectura, capacidades eliminadas, usuario `nobody` (65534:65534),
`no-new-privileges`, límite de pids 64, tmpfs `/tmp` de 16 MiB sin
ejecución, memoria y swap 256 MiB, CPU 0.50, tiempo de pared 10 s
(+10 s de gracia al cliente), entrada ≤ 8 MiB y salida ≤ 1 MiB,
imagen `--pull=never`. Cada ejecución usa una etiqueta única
`hdb282-session`; al terminar se comprueba que no queda ningún
contenedor con esa etiqueta (y se retiran si quedara alguno,
registrándolo como fallo). Ningún dato sale del contenedor salvo
el JSON de salida acotado y el marcador de llamadas; no hay
secretos en la entrada sintética ni en el recibo.

## Reversión y retirada

No hay punteros de canal publicados que retirar: el manifiesto es
declarativo y ningún perfil lo consume todavía como `stable`. Para
retirar el paquete, elimina `deploy/code-mode/` y
`compat/evidence/hdb-282/` y revierte los commits de HDB-282 en
orden inverso; `code_mode.rs` vuelve a la referencia por etiqueta
anterior y desaparecen `check_environment`, las constantes de pin
y sus tests. La rotación del pin (otra versión de Python) exige
actualizar a la vez `PINNED_IMAGE_DIGEST`/`DEFAULT_IMAGE` en Rust
y `image` en `manifest.json`, regenerar el recibo y actualizar el
hash esperado: los tests de cruce fallan si alguna parte deriva.

## Límites declarados

- El pin por digest cubre la identidad de la imagen; no certifica
  que una imagen local con ese digest sea segura más allá de la
  procedencia del registro consultado al obtenerla.
- `check.py` duplica el prelude y los flags del ejecutor Rust
  como espejo offline; el hash de salida esperado del recibo es
  la detección de deriva entre ambos.
- Las sondas negativas del recibo usan rutas inexistentes y un
  digest de ceros; demuestran el cierre en falso sin necesidad de
  desinstalar Podman ni borrar la imagen real.
- Plataforma operada en la evidencia: linux/amd64 con Podman
  rootless. Otras plataformas requerirán su propio recibo.
