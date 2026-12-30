# Kit desconectado y espejo offline (HDB-306, KUBE-31)

El kit desconectado es un directorio (y su tarball opcional) que
viaja a un entorno aislado y se reimporta allí verificando
firmas y digests antes de instalar. Alcance honesto del «sin
red» (dictamen goldfish de HDB-306): la única garantía de
kernel es correr la verificación completa dentro de un
contenedor `--network=none`; en el anfitrión, la reimportación
y la instalación usan destinos loopback/ficheros locales (con
proxy muerto ambiental si se desea), sin namespace de red
propio salvo que el operador lo imponga. Lo genera
[`build_kit.py`](build_kit.py) y lo verifica
[`verify_kit.py`](verify_kit.py) —ambos viajan dentro del kit—;
[`catalog/`](catalog/eligibility.md) guarda la evaluación de
Artifact Hub/MCP Registry y las plantillas de registro (sin
registrar nada: ver la decisión allí). La evidencia reproducible
de esta entrega vive en
[`compat/evidence/hdb-306/`](../../compat/evidence/hdb-306/README.md).

## Estructura del kit

| Pieza | Contenido |
| --- | --- |
| `oci-layout/` | Layout OCI con tres manifiestos por digest: imagen de app (`hodei-boards/image`), chart OCI (`charts/hodei-boards`) e imagen de mantenimiento (`hodei-boards/maintenance`, la `python:3.12-slim` del Job de HDB-299) |
| `cli/` | Paquete instalable local (HDB-283): binario build-once, web, completados y utilidades |
| `sdk/` | Tarball npm del SDK (HDB-284), empaquetado por su carril real, nunca publicado aquí |
| `charts/` | El mismo chart en tarball `helm package` (respaldo si el registro de destino no acepta OCI) |
| `descriptors/` | JSON del manifiesto de registro de cada pieza OCI (bytes exactos por digest) |
| `provenance/` + `sbom/` | Procedencia firmada y SBOM por pieza (carril HDB-291: puerta `cargo audit` estricta + SBOM desde `cargo metadata`; `syft` no estaba en el host de evidencia, así que el SBOM del kit es ese carril acreditado, declarado en el manifiesto). El verificador comprueba un **subconjunto SPDX-2.3** (digest contra el manifiesto, JSON parseable, `spdxVersion` SPDX-2.3 y lista de paquetes no vacía), no una validación plena del SBOM |
| `sbom.spdx.json` | SBOM del kit (el de la pieza CLI, enlazado por digest en manifiesto y catálogo); en la corrida de evidencia: 245 entradas (244 dependencias + el artefacto binario) |
| `texts/` | Guías del operador a rutas relativas del repo (`deploy/oci/`, `deploy/promotion/`, esta guía, `docs/`, `packaging/`, licencias) |
| `trust-root.pub` / `trust-root.json` | Clave pública del kit y su huella fijada (pin + emisor) |
| `catalog-metadata.json` | Perfiles, soporte y versión verificable: digest de cada artefacto y versión exacta, contrastados contra el manifiesto firmado |
| `kit-manifest.json` (+ `.bundle.json`) | SHA-256 y tamaño de cada fichero del kit, piezas y raíz; firmado offline con cosign (config de firma vacía: sin Fulcio/Rekor/TSA) |
| `build-receipt.json`, `verify_kit.py`, `build_kit.py` | Recibo build-once (HDB-279), verificador y exportador para actualizar el espejo |

Toda referencia a imagen o chart es por digest
(`repo@sha256:…`); ningún `:latest`. El kit **no se versiona en
git**: se versionan los scripts, los metadatos de catálogo y la
evidencia (recibo con los digests de la corrida de laboratorio).
El directorio generado y su tarball quedan fuera del árbol; el
runner de evidencia los crea en su temporal y los destruye,
salvo `--keep-kit`.

## Exportar el kit (lado con red)

Prerequisitos: binario del carril build-once sobre árbol limpio,
imagen de app construida por digest, imagen de mantenimiento y
chart OCI subidos a un registro fuente (el de laboratorio del
ejercicio es `registry:2` en loopback; en producción, el
registro del operador). Ejemplo de laboratorio:

```sh
CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \
  python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
  --receipt target/hdb279-receipt.json
# …build de la imagen (deploy/oci/) y push por digest de app,
# mantenimiento y chart al registro fuente $SRC (host:puerto)…
python3 deploy/disconnected-kit/build_kit.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --build-receipt target/hdb279-receipt.json \
  --source-registry "$SRC" \
  --app-digest sha256:<digest-app> \
  --maint-digest sha256:<digest-mantenimiento> \
  --chart-digest sha256:<digest-chart> --chart-version 0.2.0-rc.1 \
  --kit-out /tmp/hodei-boards-kit \
  --tarball /tmp/hodei-boards-kit.tar.gz
python3 deploy/disconnected-kit/verify_kit.py --kit /tmp/hodei-boards-kit
```

Firma: sin `--signing-key`, `build_kit.py` genera un par cosign
efímero, firma piezas y manifiesto, y destruye la clave privada
(la base queda declarada en el pin; es una raíz de ejercicio y
no puede emitir más kits). Para un kit de operador se pasa
`--signing-key <clave fuera del repo> --issuer <identidad>`; la
clave nunca entra en el repo ni en el kit.

## Crear el espejo offline (lado aislado)

En el entorno destino, con el kit ya copiado (USB, disco,
artefacto interno). La verificación del paso 1 es la parte con
garantía de kernel si se corre en un contenedor
`--network=none` (el kit por stdin o montado, más el binario
`cosign`); los pasos 2–5 del anfitrión hablan solo con el
registro loopback del paso 2 y con ficheros locales — sin
namespace de red propio salvo que el operador lo imponga antes
de ejecutarlos:

```sh
# 1. Verificar el kit antes de tocar nada (digests, firmas
#    cosign offline contra la clave pública del kit, layout OCI,
#    SBOM y catálogo). La huella del kit debe venir anclada
#    fuera del propio kit (recibo de entrega / canal out-of-band):
#    sin --expected-fingerprint solo se comprueba consistencia
#    interna, no confianza (una raíz sustituida por completo —
#    par de claves, pin y manifiesto re-firmados — la supera).
http_proxy=http://127.0.0.1:9 https_proxy=http://127.0.0.1:9 \
  python3 verify_kit.py --kit hodei-boards-kit \
  --expected-fingerprint <huella-sha256-del-recibo>
#    Esperado: HDB306-KIT-PASS … Un byte alterado, una pieza
#    ausente o una firma de otra clave ⇒ HDB306-KIT-FAIL con reason=…

# 2. Levantar el registro local del espejo (loopback).
podman run -d --name espejo-registry -p 127.0.0.1:5000:5000 \
  docker.io/library/registry:2

# 3. Reimportar cada pieza del layout por digest (los digests
#    exactos salen de kit-manifest.json → pieces.oci):
skopeo copy --dest-tls-verify=false \
  oci:hodei-boards-kit/oci-layout:app-<digest12> \
  docker://127.0.0.1:5000/hodei-boards/image@sha256:<digest-app>
skopeo copy --dest-tls-verify=false \
  oci:hodei-boards-kit/oci-layout:chart-<digest12> \
  docker://127.0.0.1:5000/charts/hodei-boards@sha256:<digest-chart>
skopeo copy --dest-tls-verify=false \
  oci:hodei-boards-kit/oci-layout:maintenance-<digest12> \
  docker://127.0.0.1:5000/hodei-boards/maintenance@sha256:<digest-mant>

# 4. Confirmar que el espejo sirve los mismos digests:
curl -sI -H 'Accept: application/vnd.oci.image.manifest.v1+json' \
  http://127.0.0.1:5000/v2/hodei-boards/image/manifests/sha256:<digest-app> \
  | grep -i docker-content-digest   # debe ser el mismo digest

# 5. Instalar desde lo reimportado (chart OCI y imagen por digest):
helm pull --plain-http oci://127.0.0.1:5000/charts/hodei-boards \
  --version <chart-version>
helm install boards oci://127.0.0.1:5000/charts/hodei-boards \
  --plain-http --version <chart-version> -n <namespace> \
  --set image.repository=<registro-espejo>/hodei-boards/image \
  --set-string image.digest=sha256:<digest-app> --set bootstrap=true
```

## Actualizar el espejo a un kit nuevo

1. Exportar el kit nuevo en el lado con red (arriba) y copiarlo
   al destino. Los kits son inmutables: cada versión lleva su
   manifiesto firmado y sus digests; no se mezcla un kit con
   piezas de otro.
2. Repetir los pasos 1–5: `verify_kit.py` rechaza cualquier
   cruce (fichero que no hashea al manifiesto firmado, digest de
   catálogo distinto, firma de otra raíz).
3. Reimportar sobre el **mismo** registro del espejo: los
   manifiestos nuevos conviven por digest con los viejos (el
   registro es por contenido); promocionar es instalar con el
   digest nuevo, y volver atrás es reinstalar con el digest
   anterior y el PVC conservado (`helm.sh/resource-policy:
   keep`, guía de promoción en `texts/deploy/promotion/`).
   Nunca se sobrescribe un manifiesto existente (los digests
   son el contenido: mismo digest, mismos bytes, verificado en
   el paso 4).

## Negativos que `verify_kit.py` debe rechazar

| Manipulación | `reason=` esperado |
| --- | --- |
| Un byte cambiado en un tarball/fichero | `digest-mismatch` |
| Pieza borrada del kit | `piece-missing` |
| `kit-manifest.json` editado (o bundle de otra clave) | `signature-invalid` |
| Clave pública sustituida por otra (pin interno intacto) | `root-fingerprint-mismatch` |
| Raíz sustituida por completo (par/clave/pin/manifiesto regenerados) | pasa la consistencia interna; solo la rechaza `--expected-fingerprint` → `external-fingerprint-mismatch` |
| Digest alterado en `catalog-metadata.json` sobre el kit firmado | `digest-mismatch` (el paso de ficheros va antes que el de catálogo) |
| Digest de catálogo erróneo con el manifiesto re-firmado sobre ese catálogo (forma «bug del exportador») | `catalog-digest-mismatch` (solo cubierto por test unitario: exige re-firmar) |
| Fichero añadido que el manifiesto no lista | `unlisted-file` |
| Referencia `:latest` introducida en manifiesto/catálogo | `latest-reference` |

## Catálogos públicos

Sin registro en esta entrega (decisión y requisitos reales en
[`catalog/eligibility.md`](catalog/eligibility.md)): Artifact
Hub necesita cuenta y control del namespace OCI público; el MCP
Registry necesita control probado del namespace del nombre
(`io.github.<owner>` vía `mcp-publisher login github`, o
reverse-DNS) y una URL remota pública —la certificación
KUBE-29 del MCP remoto ya existe (HDB-305)—. Las anotaciones del
chart, `artifacthub-repo.yml`, `server.json` de plantilla y el
procedimiento de alta quedan listos para el operador.

## Límites honestos

- La raíz del kit de laboratorio es efímera de ejercicio (ni
  KMS ni keyless OIDC: es el mismo límite declarado desde
  HDB-291); un kit del operador firma con su clave
  (`--signing-key`) o su KMS.
- El espejo de laboratorio es un `registry:2` en loopback; el
  procedimiento es el mismo protocolo OCI que usaría un
  registro del operador, sin autenticación en este ejercicio.
- Windows/macOS: sin ejercitar.
