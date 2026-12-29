# Evidencia HDB-283 (KUBE-06): paquete instalable verificado en máquina limpia

## Qué se entrega

Paquete versionado e instalable sin root, construido solo desde el
recibo build-once (HDB-279): binario release, bundle web,
completados, avisos de licencias y utilidades, con requisitos
declarados (plataforma/glibc del recibo) y manifiesto SHA-256 por
fichero. El instalador verifica integridad, recibo y plataforma
**antes** de tocar el prefijo; solo tras verificar instala en
`versions/<versión>-<rev12>/` y repunta `current` atómicamente.
`rollback.sh` vuelve a N−1 sin reinstalar y `uninstall.sh` conserva
los proyectos del usuario (viven fuera del prefijo).

**Sin firma criptográfica**: el repo no tenía infraestructura de
claves (HDB-28 tampoco) y no se inventa ninguna. La integridad se
fija con el manifiesto de hashes más el recibo build-once embebido,
cruzados entre sí; el SHA-256 de `package-manifest.json` se imprime
al construir para fijarlo fuera del paquete si se necesita un ancla
externa. Ninguna clave queda en el repo ni en esta evidencia.

Deriva concurrente corregida: el digest de `packaging/install.sh`
en `deploy/install-manifest.json` estaba desfasado (señalado por
HDB-285); se recalcula y el validador vuelve a PASS.

## Comando reproducible (sin secretos)

```sh
python3 packaging/test_release_package.py
python3 deploy/validate_install_manifest.py && python3 -m unittest deploy.test_validate_install_manifest
python3 compat/evidence/hdb-283/run_package_exercise.py
```

El runner ejercita: build-once de v1 con árbol limpio, empaquetado,
instalación desde tarball en prefijo vacío temporal, negativos AC2
sobre el prefijo vivo, build real de una segunda versión (worktree
temporal con un commit marcador, retirada al terminar), switch,
rollback a N−1 y desinstalación con proyecto centinela. Cargo corre
en serie con `CARGO_BUILD_JOBS=2` en un target dedicado. Recibo en
`receipt.json` de esta carpeta.

## Resultados (recibo `receipt.json`)

14/14 checks PASS. AC1 PASS (11 checks), AC2 PASS (3 checks).

| Check | AC | Resultado |
| --- | --- | --- |
| build_v1, package_v1 | AC1 | PASS (build-once + empaquetado, 37 ficheros) |
| install_v1_from_tarball_clean_prefix | AC1 | PASS (`current -> versions/0.1.0-d42be5152e93`) |
| tampered_byte_rejected_prefix_untouched | AC2 | PASS (`file-hash-mismatch`, snapshot idéntico) |
| wrong_platform_rejected_prefix_untouched | AC2 | PASS (`platform-mismatch` aarch64 simulada) |
| old_glibc_rejected_prefix_untouched | AC2 | PASS (`glibc-too-old`: requiere >=2.39, simulada 2.36) |
| build_v2, package_v2, install_v2_switches_current | AC1 | PASS (`0.1.0-f47b1e5ac710`) |
| rollback_to_nminus1_without_reinstall | AC1 | PASS (vuelve a `d42be5152e93` sin copiar nada) |
| uninstall_removes_only_installer_owned | AC1 | PASS (solo `versions/`, `current`, `bin/`) |
| uninstall_preserves_sentinel_project | AC1 | PASS (centinela intacto; fichero ajeno conservado) |

Versiones construidas:

- v1: fuente `d42be5152e931eca8242633beaf1415a9cc201de`, artefacto
  SHA-256 `fcd5150a…aaef6`, manifiesto de paquete `2b6a8891…2257`,
  tarball `66acd78d…4fd933f35dce5535a4`, `glibc_required=2.39`
  (base: symbol-versions, sin sondas de runtime en esta corrida).
- v2: fuente `f47b1e5ac710bba2332f3f72715d416c8cf4451d` (HEAD + commit
  marcador en worktree temporal), artefacto `08c55e33…ef6f7dfbea6a6caf2d4`,
  manifiesto `dcf865ad…e9`.

Host del ejercicio: Linux x86_64, glibc 2.44,
`MemAvailable 76686136 kB` al inicio (≈73 GiB; nunca bajó del umbral
de 20 GiB, sin builds en bucle).

Pruebas unitarias del paquete: 11/11 PASS
(`packaging/test_release_package.py`, binario stub + recibo falso a
través de las CLI reales; incluye idempotencia, tarball, recibo
manipulado y rechazo en `make_package.py`).

## NOT_RUN y límites honestos

- Windows y macOS: sin host; el instalador rechaza triples ajenos
  por el chequeo de plataforma (probado con plataforma simulada).
- Firma criptográfica: inexistente; no se simula ninguna.
- Instalación en clúster real y publicación/registry: fuera de
  alcance (KUBE-13); el perfil `local` sigue en canal `candidate`.
- Cableado a PipelineK: no se añade etapa nueva; la puerta ejecutable
  son los comandos anteriores y sus pruebas.
- `glibc_required` de esta corrida descansa en inspección de
  símbolos (sin sondas de runtime): el suelo declarado es el del
  recibo, ni más fuerte ni más débil.

## Reversión

```sh
git revert --no-edit <commit-evidencia> <commit-implementacion>
```

Vuelve `packaging/install.sh` a su forma previa a HDB-283 y retira
`make_package.py`, `rollback.sh`, `uninstall.sh`, el README de
packaging, las pruebas, esta evidencia y restaura el digest anterior
en `deploy/install-manifest.json`. Los prefijos ya instalados con la
nueva disposición no se migran: se desinstalan con
`packaging/uninstall.sh` y se reinstalan con el instalador anterior
solo si hiciera falta (sus proyectos nunca estuvieron en el prefijo).
