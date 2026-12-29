# HDB-296 — Publicar la candidata en un registro de pruebas (KUBE-12)

## Qué se entrega

Publicación real de la candidata en un **registro OCI local de
verdad**: un contenedor `registry:2` publicado solo en loopback
con autenticación Bearer por servidor de tokens propio
(`scripts/staging_token_server.py`). El principal publicador
recibe un token con `pull+push+delete` acotado al prefijo
`hdb296/*`; el principal consumidor, solo `pull`. Los alcances
los hace cumplir **el registro** (JWT RS256 con `x5c` verificado
contra el bundle raíz), no la cortesía del cliente: un push del
consumidor recibe 401 aunque lo intente con `podman push`.

La candidata se publica por digest con un **índice firmado e
inmutable** (`hdb296/index:<versión>`, copia en `index.json` de
esta carpeta): versión → digest de cada artefacto (tar del
paquete HDB-283, imagen OCI HDB-285 subida con `podman push`,
chart empaquetado HDB-280/293, tarball npm del SDK HDB-284),
manifiesto de componente y referencias por digest a procedencia
firmada, bundle, SBOM, recibo build-once HDB-279 y raíz fijada.
Semántica:

- misma versión + mismos digests → reintento inocuo
  (`HDB296-NOOP`, sin mover tags ni refirmar);
- misma versión + hash distinto → aborta
  (`reason=version-conflict`) antes de escribir manifiesto alguno;
- firma retirada o blob ausente → el consumidor aborta
  (`signature-missing`, `blob-missing`) y no entrega nada.

El segundo principal es un proceso separado con credenciales
solo-lectura que descarga **por digest** desde el índice,
verifica la firma del índice y cada procedencia con
`scripts/verify_provenance.py` (HDB-291), contrasta SBOM y
recibo contra lo firmado, comprueba la integridad de los
tarballs (manifiesto interno del paquete cruzado por fichero;
Chart.yaml del chart) y hace un `podman pull` real de la imagen
por digest. Todo ello offline respecto a terceros: proxy muerto
en el entorno del consumidor; la única red es loopback contra
el staging.

**Firma.** Como la clave efímera de HDB-291 fue destruida, este
ejercicio declara una **continuación del ejercicio 291**: par
cosign efímero nuevo, privado destruido tras firmar, huella y
clave pública fijadas solo en esta carpeta
(`trust-root.pub`/`trust-root.json`,
`d18a86e4…48074c97`). La raíz fijada de HDB-291 en
`security/signing/` no se toca y su carril sigue verificando.

**Limpieza.** Política escrita en
[`cleanup-policy.md`](cleanup-policy.md): los índices, recibos
y procedencias de versiones retenidas no se borran nunca; GC
solo purga blobs no referenciados y aborta sin borrar si algún
índice retenido no puede leerse.

## Comando reproducible (sin secretos)

```sh
CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_JOBS=2 \
  python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
  --receipt /tmp/hdb296-out/hdb279-receipt.json
python3 packaging/make_package.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --receipt /tmp/hdb296-out/hdb279-receipt.json \
  --out /tmp/hdb296-out/pkg \
  --tarball /tmp/hdb296-out/hodei-boards-0.1.0-<rev12>.tar.gz
python3 compat/evidence/hdb-296/run_staging_exercise.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --build-receipt /tmp/hdb296-out/hdb279-receipt.json \
  --package-tarball /tmp/hdb296-out/hodei-boards-0.1.0-<rev12>.tar.gz
python3 scripts/test_publish_staging.py   # carril PipelineK "publish-staging"
```

El runner levanta token server + `registry:2` en loopback
(almacenamiento en su directorio de trabajo, destruido al
terminar junto con toda credencial), firma los cuatro
artefactos con el par efímero declarado, publica y verifica
como consumidor, ejercita los negativos, destruye las claves y
reverifica la evidencia solo con la pública. Nada sale de
loopback y ningún secreto queda en esta carpeta (escaneo
`secret_scan`).

## Resultados (recibo `receipt.json`)

32/32 checks PASS; AC1 PASS y AC2 PASS. Versión publicada:
`0.1.0-7b0ba2811caa` (fuente
`7b0ba2811caa3441afa54047b82d98dcd2a80153`, binario
`a636f318…547f0b`); manifiesto del índice
`sha256:c790245e…2fe4a`; manifiesto de imagen
`sha256:1235dceb…d72c73`. Carril `publish-staging`: PASS
completo contra un registro efímero (`HDB296-LANE-PASS`).

| Bloque | Resultado |
| --- | --- |
| `oci_build`, `helm_package`, `npm_pack_lane` | PASS (imagen `--pull=never`, chart `0.2.0-rc.1`, SDK por el carril HDB-284 con Node 24.21) |
| `issue_package/chart/sdk/oci_descriptor` | PASS (procedencias firmadas + SBOM, corte estricto de vulnerabilidades) |
| `image_push_publisher`, `publish_positive`, `index_saved` | PASS (push real por digest; índice firmado) |
| `consumer_verify_positive` | PASS (otro principal: índice, firmas, SBOM, tarballs y pull de imagen por digest, con proxy muerto) |
| `retry_identical_noop` | PASS (mismo digest de índice, sin reescribir) |
| `sign_modified_chart` + `version_conflict_aborts` | PASS (`version-conflict` antes de mover tags) |
| `signature_loss_aborts_consumer` + `consumer_verify_after_restore` | PASS (borrar el bundle aborta; resubirlo por digest restaura) |
| `unknown_digest_aborts` | PASS (`index-missing` con digest `sha256:000…`) |
| `consumer_publish_rejected`, `consumer_image_push_rejected` | PASS (401 del registro a API y a `podman push`) |
| `gc_deletes_only_orphan`, `retained_candidate_survives_gc` | PASS (solo el huérfano; la retenida reverifica) |
| `private_keys_destroyed`, `secret_scan`, `reverify_*_after_destruction` | PASS (sin material privado en evidencia ni logs) |

Host: Linux x86_64, cosign v3.1.7, podman 6.2.1, helm v4.3.3,
Node 24.21.0, Python 3.15.3; `MemAvailable` ≈74 GiB.

## NOT_RUN y límites honestos

- **Registro por red / externo (GHCR, npm, Docker Hub): NOT_RUN.**
  Sin credenciales del operador para ello (decisiones previas
  de HDB-284/285); el staging ejercitado es un `registry:2`
  real en loopback, no una simulación: mismo protocolo OCI,
  mismos digest y mismos alcances Bearer que usaría un registro
  del operador. Nada se ha publicado fuera de localhost.
- **Raíz de producción (KMS/keyless OIDC): NOT_RUN**, misma
  sonda que HDB-291. La raíz de esta evidencia es efímera de
  ejercicio y no puede emitir tras destruirse el privado.
- **El registro del ejercicio es efímero**: su almacenamiento
  vive en el directorio de trabajo del runner y se destruye con
  él; la evidencia versionada conserva índice, procedencias,
  SBOM y recibo para reverificar offline, pero los blobs no
  están en el repo. Un staging duradero del operador montaría
  el mismo contrato sobre su registro con persistencia.
- `registry:2` con auth por token no distingue en el propio
  binario más que los alcances `pull`/`push`/`delete` por
  repositorio: el mínimo de prefijo y de acción lo concede el
  servidor de tokens; un registro de producción debería usar
  su IdP con la misma matriz de alcances.
