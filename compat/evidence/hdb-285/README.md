# HDB-285 — Imagen OCI unificada Podman/Docker (KUBE-09)

Base de código: `846abf8` (rama `task/hdb-285`), sobre `main`
`0421a09`. El binario de la imagen sale del carril build-once
(HDB-279) en un `CARGO_TARGET_DIR` dedicado de este worktree:
revisión embebida `846abf854d5c`, perfil `release`, glibc requerida
2.39, SHA-256 del artefacto
`cb8ccea9cfc4bc9d441c36044c9d0b9052a4aa377a69bd235d7ccd73d610c443`.
Este directorio guarda los dos recibos generados por
`scripts/oci_image_check.py` (12 sondas cada uno): el de Podman
(`receipt.json`) y el del CLI de Docker (`receipt-docker-cli.json`).

## Qué cambia

- Una sola definición, [`deploy/oci/Dockerfile`](../../../deploy/oci/Dockerfile),
  para Podman y Docker: mismo binario build-once sin reconstruir,
  sintaxis portable, base `debian:trixie-slim` fijada por digest
  `sha256:8aa5a7bf…b44a0` y paquetes `busybox-static=1:1.37.0-6+b9` y
  `ca-certificates=20250419+deb13u1` por versión exacta. Se eliminan
  `deploy/oci/Dockerfile.runtime` y el build multi-etapa desde
  código.
- Metadatos OCI (título, versión y revisión ligadas al `--version`
  del binario, licencia MIT), usuario `boards` uid/gid 10001,
  `STOPSIGNAL SIGTERM`, `HEALTHCHECK` con `busybox wget`.
- Entrypoint explícito ([`entrypoint.sh`](../../../deploy/oci/entrypoint.sh)),
  convergente con el helper `startupScript` del chart Helm: sin
  init silencioso (fuera `… || true` y la redirección a `/dev/null`);
  bootstrap solo con `HODEI_BOARDS_BOOTSTRAP=1` sobre volumen vacío;
  estado parcial rechazado sin escribir; el último paso es `exec`,
  así que el binario es el PID 1 y recibe SIGTERM sin init intermedio.
- Licencias del SO por referencia y procedencia en
  [`deploy/oci/OS-LICENSES.md`](../../../deploy/oci/OS-LICENSES.md),
  siguiendo el patrón de HDB-278/HDB-282: ningún texto inventado; los
  textos de cada paquete viajan en la imagen
  (`/usr/share/doc/<paquete>/copyright`) y el inventario instalado
  se genera en el build (`os-packages.tsv`).
- Consumidores actualizados: etapa `ops-image` de `pipeline.kts`
  (ejecuta el verificador reutilizando el artefacto build-once),
  descripción de la suite en `scripts/impact_select.py`, runner de
  evidencia HDB-36 (`compat/runner/hdb36_receipt.py`: staging nuevo
  y pierna de build único), manifiesto de instalación
  (`deploy/install-manifest.json` con el sha256 del nuevo descriptor)
  y su test.

## Comandos y resultados

| Comprobación | Resultado |
| --- | --- |
| `python3 scripts/test_oci_image.py` (15 tests: semántica del entrypoint con stub y contrato del Dockerfile) | PASS |
| `python3 scripts/test_impact_select.py` (90 tests) | PASS |
| `python3 deploy/test_validate_install_manifest.py` (12 tests) | PASS |
| `python3 scripts/build_once.py --expect-sha 846abf8…` | PASS (`glibc_required=2.39`) |
| `python3 scripts/oci_image_check.py --binary <build-once> --runner podman --receipt compat/evidence/hdb-285/receipt.json` | **PASS: AC1 PASS, AC2 PASS (12/12 sondas)** |
| Ídem con `--runner docker … --receipt compat/evidence/hdb-285/receipt-docker-cli.json` | **PASS: AC1 PASS, AC2 PASS (12/12 sondas) contra el socket local** (véase la nota Docker) |
| `python3 scripts/debt_warn.py check` | PASS (`newBlocking=0`; 3 avisos heredados) |
| `python3 deploy/validate_install_manifest.py --repo-root .` | FAIL preexistente ajeno: `sha256 mismatch for packaging/install.sh` ya presente en la base `0421a09` (fichero no tocado aquí; el descriptor OCI nuevo sí valida) |
| Regeneración completa del recibo HDB-36 | NOT_RUN en esta tarea (recibo histórico intacto; el runner queda actualizado y compilado, y sus rutas de build se ejercitan vía `oci_image_check.py`) |

Sondas de los recibos (idénticas en ambos corredores): `image_build`,
`image_metadata` (usuario, entrypoint, CMD, etiquetas, variables,
puerto 6420, señal), `image_healthcheck_present`,
`binary_identity_in_image` (el `--version` dentro de la imagen es el
del binario build-once), `runs_as_uid_10001` (`10001/10001/boards`),
`no_git_python_podman_in_image` (ausentes git, python3, python,
podman, docker, cargo y rustc), `read_only_root_refuses_write`
(raíz `--read-only` con tmpfs en `/tmp`),
`empty_without_bootstrap_refused_no_write` (exit 1 y volumen vacío),
`partial_state_refused_no_write` (exit 1,
`Existing data requires recovery`, listado antes/después idéntico,
sin `config.yml`), `empty_with_bootstrap_serves` (`/healthz` 200 y
`/readyz` con `"ready":true`), `sigterm_clean_exit`
(`kill -s SIGTERM` directo al PID 1: exit 0 en ~0,1–1,1 s) y
`restart_without_bootstrap_serves` (mismo volumen sin bootstrap:
`/readyz` 200).

## Nota honesta sobre Docker

En esta máquina el CLI Docker 27.3.1 apunta a
`DOCKER_HOST=unix:///run/user/1000/podman/podman.sock` y el servidor
se identifica como `6.2.1`, el mismo número que `podman --version`:
**no hay un Docker Engine real al que probar; lo que se ejercitó es
la construcción y ejecución con el CLI de Docker contra la API de
compatibilidad de Podman, todo PASS**. La paridad con un Docker
Engine real queda garantizada por construcción (un único
`Dockerfile` con sintaxis exclusivamente portable, sin opciones de
Podman) y declarada **NOT_RUN** para el motor real, no disfrazada.
El recibo del CLI de Docker conserva `dockerServerVersion: 6.2.1`
para que cualquier revisión pueda verlo sin fiarse de este texto.

## Riesgos residuales

- Los paquetes fijados por versión saldrán del pool de Debian con
  el tiempo; el build fallará cerrado y la actualización (digest +
  versiones + `OS-LICENSES.md`) será deliberada, nunca silenciosa.
- La base por digest exige que el almacén local la tenga (el
  verificador se niega a descargarla: BLOCKED exit 2). Los
  identificadores de imagen difieren entre corridas por metadatos
  de construcción; el contenido (binario, entrypoint, textos
  legales) es idéntico y queda ligado por el SHA-256 del binario.
- El chart Helm mantiene su propio script de arranque por
  `command:`; la convergencia imagen/chart es semántica y está
  fijada por tests, no por compartir el mismo fichero.
