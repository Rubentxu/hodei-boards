# HDB-291 — Firmar cada artefacto y su procedencia (KUBE-11)

## Qué se entrega

Carril de firma offline y su verificador para el consumidor.
Por cada artefacto se emite un **manifiesto de procedencia**
JSON (digest SHA-256 del artefacto, `source_sha`, recibo
build-once HDB-279 referenciado por digest y campos, emisor,
huella de la raíz, SBOM por digest y resultado de la puerta de
vulnerabilidades) firmado con `cosign sign-blob` y configuración
de firma vacía: sin Fulcio, sin subida a Rekor —ningún bundle
de esta evidencia contiene `tlogEntries`—, sin TSA y sin red.
También se firma directamente los bytes del artefacto (bundle
`.artifact.bundle.json` junto a cada procedencia).

La raíz de confianza es independiente del artefacto y vive en
el repo: `security/signing/trust-root.pub` con su huella
SHA-256 fijada en `security/signing/trust-root.json`
(`4c6a69f6…c0647bb`). El verificador contrasta primero esa
huella; un firmante o raíz distinta aborta antes de fiarse de
nada más.

**SBOM** (SPDX 2.3 JSON, subconjunto documento+paquetes):
`cargo metadata --filter-platform x86_64-unknown-linux-gnu`
(la metadata sin filtro no resuelve offline: `etcetera 0.8.0`
no está en caché, como ya registró HDB-278), aristas
normal+build alcanzables desde el paquete binario
`hodei-boards`, cruzado con los checksums de `Cargo.lock`
(una discordancia metadata↔lock aborta). Alcance exacto de
esta corrida: **244 crates de dependencias** incluidos;
381 paquetes en el lock; los 137 omitidos (dev-only u
otros targets, incluidos crates de features opcionales no
presentes en el grafo resuelto por defecto) se enumeran uno a
uno en `sbom.scope.omitted_lock_packages` de cada
procedencia. Los paquetes del sistema operativo de la imagen
OCI no forman parte del SBOM: su inventario es el de HDB-285.

**Puerta de vulnerabilidades** (`security/signing/vuln-policy.json`):
criterio bloqueante declarado = cualquier entrada en
`vulnerabilities.list` de `cargo audit --no-fetch`, salvo
excepción vigente en `vuln-exceptions.json` (justificación no
vacía y `expires` no caducada; una excepción caducada nunca
cubre). Los avisos `unmaintained`/`unsound`/`yanked` se
registran en la procedencia, sin bloquear. La base de avisos
incompleta aborta en modo estricto (defecto): se exige checkout
git con HEAD resoluble, `crates/` no vacío y
`advisory-count >= 1000`; `--allow-incomplete-advisories`
degrada declarando `advisory_db_complete=false` en lo firmado
y el carril de evidencia nunca lo usa. En esta corrida el
audit real dio **0 vulnerabilidades** (1691 avisos en base,
HEAD `bc59f0e1…` de 2026-12-24; avisos no bloqueantes:
3 unmaintained, 2 unsound) y `vuln-exceptions.json` va vacío.

## Comando reproducible (sin secretos)

```sh
CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_JOBS=2 \
  python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
  --receipt /tmp/hdb291-out/hdb279-receipt.json
python3 packaging/make_package.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --receipt /tmp/hdb291-out/hdb279-receipt.json \
  --out /tmp/hdb291-out/pkg \
  --tarball /tmp/hdb291-out/hodei-boards-0.1.0-<rev12>.tar.gz
python3 compat/evidence/hdb-291/run_signing_exercise.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --build-receipt /tmp/hdb291-out/hdb279-receipt.json \
  --package-tarball /tmp/hdb291-out/hodei-boards-0.1.0-<rev12>.tar.gz \
  --with-oci
python3 scripts/test_sign_artifacts.py   # carril PipelineK "signing"
```

El runner genera un par cosign efímero en su directorio de
trabajo (fuera del repo), instala **solo la clave pública y la
huella fijada** en `security/signing/`, firma y verifica, y
destruye toda clave privada antes de reverificar la evidencia
solo con la pública. Regenerar la evidencia rota la raíz a
propósito: los bundles nuevos corresponden a la huella nueva
fijada en el mismo commit. Verificación del consumidor:

```sh
python3 scripts/verify_provenance.py \
  --artifact <artefacto> --provenance compat/evidence/hdb-291/provenance-<x>.json \
  --signature compat/evidence/hdb-291/provenance-<x>.json.bundle.json \
  --sbom compat/evidence/hdb-291/sbom-<x>.json
# Sin los bytes (no versionados): --provenance-only, con el
# digest declarado como NOT_CHECKED en la salida.
```

## Resultados (recibo `receipt.json`)

23/23 checks PASS; AC1 PASS y AC2 PASS. Pruebas del carril:
22/22 PASS (`scripts/test_sign_artifacts.py`, pares efímeros en
temporal, con proxy muerto 127.0.0.1:9 para probar la
verificación sin red; `unshare -n` no está permitido en este
sandbox).

| Bloque | Resultado |
| --- | --- |
| `issue_binary`, `verify_binary_offline` | PASS (binario `40141f2a…96861`, fuente `946a2b6a…`, SBOM 244 crates) |
| `issue_package`, `verify_package_offline` | PASS (tarball `dd894c5c…3cf395`) |
| `oci_build`, `issue_oci_descriptor`, `verify_oci_offline`, `oci_image_removed_locally` | PASS (imagen local `--pull=never`, Id `95563e83…7b4ed9fb66`; descriptor firmado, imagen borrada, nada subido a registro alguno) |
| `neg_substituted_artifact` | PASS (`artifact-digest-mismatch` al alterar 1 byte) |
| `neg_tampered_provenance` | PASS (`signature-invalid`) |
| `neg_wrong_root` | PASS (`root-fingerprint-mismatch`) |
| `neg_attacker_signed` | PASS (`issuer-root-mismatch` contra la raíz fijada) |
| `neg_vuln_blocking_synthetic`, `neg_vuln_expired_exception` | PASS (aborta sin bundle; la caducada no cubre) |
| `pos_vuln_current_exception` | PASS (emite y declara la cobertura) |
| `neg_advisory_count_thin`, `neg_advisory_db_missing_real` | PASS (`advisory-db-incomplete` en estricto) |
| `private_keys_destroyed`, `verify_*_after_key_destruction`, `secret_scan` | PASS (sin material privado en evidencia ni logs) |

Host: Linux x86_64, cosign v3.1.7, cargo-audit 0.22.2, Python
3.x del sistema; `MemAvailable` ≈72 GiB al inicio.

## NOT_RUN y límites honestos

- **KMS / keyless OIDC: NOT_RUN.** Sonda previa: sin variables
  de proveedor KMS (AWS/GCP/Azure/Vault) ni token OIDC
  ambiental utilizable en este host, y el flujo keyless exigiría
  servicios externos (Fulcio/Rekor), fuera de alcance. La cadena
  real es el par local con clave pública fijada; el contrato
  pin/verificar es el mismo que usaría una clave KMS.
- **Raíz de producción: NOT_RUN.** La raíz versionada es el par
  efímero del ejercicio, destruida tras firmar: ancla estos
  bundles y no puede emitir más. Emitir con clave de producción
  (y su ceremonia de rotación) es decisión del operador.
- **Transporte a registro: NOT_RUN.** La imagen OCI se firmó
  como descriptor local inspeccionado; no hay firma cosign
  contra registro ni subida de imagen/firmas (sin push), tal
  como se pidió. Podman local; Docker Engine real sigue
  NOT_RUN desde HDB-285.
- **Tarball npm de HDB-284: NOT_RUN en esta corrida.** El
  emisor acepta `--artifact-kind npm-tarball`, pero no se
  generó ni firmó el tarball del SDK aquí.
- **Ventana/TSA:** sin sello de tiempo de tercero; la fecha de
  la procedencia es la hora UTC de emisión declarada en el
  manifiesto firmado. Los umbrales Rekor/TSA valen 0 a propósito
  (modo offline): se pierde auditabilidad pública de
  transparencia a cambio de verificación sin red.
- Windows/macOS: sin host.

## Reversión

```sh
git revert --no-edit <commit-evidencia> <commit-implementacion>
```

Retira el carril `signing` de `pipeline.kts`, los scripts de
firma/verificación y sus pruebas, `security/signing/`, esta
evidencia y la raíz instalada por el runner. Nada publicado ni
instalado fuera del repo depende de estos ficheros.
