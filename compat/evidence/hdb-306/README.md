# HDB-306 — Kit desconectado y catálogo de comunidad (KUBE-31)

Ensayo en vivo y reproducible en una sola orden: exporta el kit
desconectado desde un registro fuente de laboratorio, lo
verifica, destruye la fuente y las etiquetas locales, lo
reimporta en un registro nuevo **en la fase de anfitrión
acotada** (destinos loopback/ficheros + proxy muerto, sin
namespace de red: `unshare -n` denegado por el sandbox, rc=1
registrado), ejercita los negativos de verificación, reverifica
con garantía de kernel dentro de un contenedor
`--network=none` y instala desde lo reimportado en un clúster
kind **efímero** `hdb306`, destruido al terminar junto con los
registros (corrección goldfish: titular «sin red» acotado,
abajo). El runner
[`run_disconnected_kit_exercise.py`](run_disconnected_kit_exercise.py)
escribe [`receipt.json`](receipt.json) con 23 checks (**AC1 PASS,
AC2 PASS, 0 FAIL**), los comandos exactos, los digests de cada
pieza y el método «sin red» con su evidencia.

El kit en sí (directorio de 72 ficheros y tarball de
130 405 010 bytes) **no se versiona en git**: es un artefacto
de exportación regenerable con
[`deploy/disconnected-kit/build_kit.py`](../../deploy/disconnected-kit/build_kit.py)
(ignorado en `.gitignore`). Se versionan los scripts, los
metadatos y esta evidencia; de la corrida quedan aquí las
copias pequeñas y verificables de
[`catalog-metadata.json`](catalog-metadata.json),
[`kit-manifest.json`](kit-manifest.json) (+ bundle) y la raíz
pública (`trust-root.pub`/`trust-root.json`), cuya verificación
`cosign verify-blob` se corroboró fuera del runner
(`Verified OK`, SHA-256 `6f4b72af…a15bfe` idéntico en la copia
de evidencia y en el kit conservado fuera del repo).

## Comando reproducible (sin secretos)

```sh
CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \
  python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
  --receipt target/hdb279-receipt.json
python3 compat/evidence/hdb-306/run_disconnected_kit_exercise.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --build-receipt target/hdb279-receipt.json
python3 deploy/disconnected-kit/test_verify_kit.py   # 11 casos offline
python3 deploy/disconnected-kit/verify_kit.py --kit <kit-generado> \
  --expected-fingerprint <huella-del-recibo>
```

El binario se construyó limpio desde `50a0acb` antes de escribir
ningún fichero de esta entrega (el recibo registra
`gitTreeDirtyAtStart=true` porque el árbol ya llevaba la
evidencia sin commitear al correr el ejercicio; la revisión
embebida es exactamente `50a0acb1b410` y ningún fichero Rust de
producto se tocó). El runner exige `MemAvailable >= 20 GiB`
(en esta pasada: 52 386 204 kB) antes de construir nada.

## Lote ejercitado (exacto)

| Pieza | Valor ejercitado |
| --- | --- |
| Binario build-once (fuente `50a0acb1b410…`) | `hodei-boards 0.1.0 (revision 50a0acb1b410, profile release)`, SHA-256 `4fc5028a…14b9` |
| Imagen de app (`hodei-boards/image`) | `sha256:0aaf47df79a7b88691358b70ff9a7ce258815252137a72c23e6a7f7099040de4` |
| Chart OCI `hodei-boards` versión `0.2.0-rc.1` | `sha256:7ae9fee147dbb7b6796bf050f0c8794563ee58fa5bb688ef57a0dfd2b93de699` (push, cabecera del registro, reimportación y `helm pull` coinciden) |
| Imagen de mantenimiento | `sha256:65372a275caf83b5ec18958dff902c46ee84f8a3199210f158dd160e7d14ba23` (la misma de HDB-304/305) |
| Paquete CLI (HDB-283) | SHA-256 `9aed5061…34ce3` |
| SDK (tarball HDB-284) | `99603b66…a0b` —**idéntico al blob de HDB-296/298/305**— |
| SBOM | Del carril HDB-291 (`cargo metadata`; `syft` no existe en el host), SHA-256 `dd8356d5…b238`, **245 entradas (244 dependencias + el artefacto binario)**; el verificador comprueba un **subconjunto SPDX-2.3** (digest contra el manifiesto, JSON parseable, `spdxVersion` SPDX-2.3, paquetes no vacíos), no un SBOM plenamente validado (alcance exacto en cada procedencia del kit) |
| Kit | 72 ficheros listados y firmados; manifiesto SHA-256 `6f4b72af…a15bfe`; tarball 130 405 010 bytes, SHA-256 `a21b3345…5d49`; raíz efímera de la corrida `ac7855cf…3471c8d` (privada destruida tras firmar) |
| Plataforma | kind v0.33.0 (nodo containerd 2.3.4 / kubelet v1.37.0), Podman 6.2.1, helm v4.3.3, skopeo 1.25.1, cosign v3.1.7, kubectl cliente v1.38.0; dos `registry:2` loopback (fuente destruido antes de reimportar; destino en la red `kind` con alias `registry`) |

## Secuencia ejercitada (AC1: exportar, reimportar e instalar; fase offline acotada abajo)

1. **Exportación**: imagen construida `--pull=never` desde el
   binario; app, mantenimiento y chart publicados por digest en
   el registro fuente; `build_kit.py` exporta el layout OCI a
   un directorio temporal, empaqueta CLI/SDK/chart por sus
   carriles reales, copia 12 textos de guía, firma procedencia+
   SBOM de las seis piezas (`cli`, `sdk`, `chartTarball`,
   `appDescriptor`, `chartDescriptor`, `maintenanceDescriptor`)
   y el `kit-manifest.json` con la raíz efímera (destruida), y
   genera [`catalog-metadata.json`](catalog-metadata.json)
   (perfiles local/privado/equipo, soporte y cada digest).
2. **«Sin red» acotado (método declarado y evidenciado en el
   recibo; corrección goldfish)**:
   - **Garantía de kernel: solo el contenedor `--network=none`**,
     y cubre la **verificación completa** del kit (los 9 checks
     de `verify_kit.py`): sonda externa `EXTERNAL_FAILED
     URLError` dentro del contenedor y `HDB306-KIT-PASS` fuera de
     toda red (el kit llega por stdin como tar porque montar el
     `/tmp` del sandbox en podman rootless está denegado, y
     cosign entra como bind de un solo fichero).
   - **Fase de anfitrión (reimportación, instalación): destinos
     loopback/ficheros + proxy muerto, SIN namespace de red.**
     `unshare -n` probado y **denegado por el sandbox** (rc=1,
     «Operación no permitida», registrado sin maquillar); el
     resto corre con proxy muerto
     (`http(s)_proxy=http://127.0.0.1:9`, `NO_PROXY=loopback`)
     y destinos exclusivamente 127.0.0.1 o ficheros locales —la
     sonda `curl https://example.com` bajo el proxy muerto
     devuelve rc=7, registrado—. `kind_create` corre además
     **antes** de las sondas offline (preparación de
     infraestructura, no parte de la fase acotada). No se afirma
     «reimportada sin red» a secas para esta fase.
3. **Reimportación**: registro fuente y etiquetas locales
   destruidos (`source_destroyed_before_reimport`, verificado
   por `podman ps` vacío); `skopeo copy` desde el layout del
   kit a un **registro nuevo**; las tres cabeceras
   `Docker-Content-Digest` coinciden con los digests del
   manifiesto firmado (`reimport_to_new_registry_digests_match`).
4. **Instalación desde lo reimportado**: `helm pull` del chart
   OCI reimportado (mismo digest) y `helm install --wait` con
   la imagen por digest en el namespace nuevo `hdb306-priv`
   (`enforce=restricted`), roll-out correcto e imagen del
   Deployment idéntica a la esperada; tarea `TASK-1` sembrada
   por túnel y releída.
5. **Recuperación básica** (sin duplicar el ensayo completo de
   respaldo/restauración de HDB-304): `rollout restart` con
   relectura de la tarea, `helm uninstall` conservando el PVC
   (mismo UID `c75a65bf…`), reinstalación con
   `persistence.existingClaim` y `bootstrap=false`, y relectura
   de la tarea. Todo bajo el entorno de proxy muerto.

## Negativos ejecutados (verify_kit.py sobre copias del kit)

| Caso | Resultado exigido y observado |
| --- | --- |
| Byte alterado en el tarball SDK | FAIL `digest-mismatch` |
| Pieza CLI borrada | FAIL `piece-missing` |
| `kit-manifest.json` editado (firma ya no cubre los bytes) | FAIL `signature-invalid` |
| Clave pública sustituida por otra (otra raíz) | FAIL `root-fingerprint-mismatch` |
| Digest de app alterado en `catalog-metadata.json` | FAIL `digest-mismatch` (el control de ficheros se aplica antes que el de catálogo; el `reason=catalog-digest-mismatch` específico —manifiesto re-firmado sobre un catálogo erróneo— lo cubre `test_verify_kit.py`, 11 casos) |

El positivo corre dos veces: en el host con proxy muerto
(`verify_kit_positive_dead_proxy`, 9 checks internos) y dentro
del contenedor `--network=none`
(`verify_kit_network_none_container`).

## Catálogo de comunidad (AC2: decisión NO registrar)

Evaluación completa con requisitos reales y fuentes oficiales
en [`deploy/disconnected-kit/catalog/eligibility.md`](../../deploy/disconnected-kit/catalog/eligibility.md).
Resumen de la decisión registrada en el recibo
(`decision_no_registration_without_namespace_control` PASS):

- **Artifact Hub: NO registrar (NOT_RUN)** — faltan la cuenta
  y el control del namespace OCI público. Listos: anotaciones
  `artifacthub.io/license` + `artifacthub.io/links` en el
  `Chart.yaml` (el chart sigue validando 195/195) y la
  plantilla `artifacthub-repo.yml` con el procedimiento oficial
  (`oras push` con tag `artifacthub.io`) documentado.
- **MCP Registry: NO registrar ni anunciar (NOT_RUN)** — la
  certificación KUBE-29 **ya existe** (HDB-305, citada y
  verificada en el recibo: 105 checks, 0 FAIL), pero el
  registro exige control probado del namespace del nombre
  (`mcp-publisher login github` / TXT DNS) y una URL remota
  pública; ninguno existe aquí (sin credenciales en el entorno
  y `mcp-publisher` ausente, registrados). Plantilla
  `server.json` remote-only lista en
  `deploy/disconnected-kit/catalog/mcp-server.template.json`.
- Los metadatos de catálogo del kit enlazan perfil, soporte y
  **versión verificable** (digest exacto de cada artefacto,
  contrastado contra el manifiesto firmado por
  `verify_kit.py` en ambas corridas).

## NOT_RUN y riesgos

- **Registro externo en Artifact Hub / MCP Registry: NOT_RUN**
  por decisión AC2 (arriba); procedimiento documentado para el
  operador.
- **Raíz de producción (KMS/keyless OIDC): NOT_RUN** — la raíz
  del kit es efímera de ejercicio, privada destruida; ancla
  este manifiesto y no puede emitir kits nuevos. Un kit de
  operador firma con `--signing-key` fuera del repo.
- **Recuperación completa con Job de respaldo (HDB-299):
  NOT_RUN aquí por diseño**; la ejercitada es la básica
  (restart + reinstalación sobre el PVC conservado). La
  completa es HDB-304.
- **Flux real, CSI `NodePublish` y enforcement de
  NetworkPolicy por el CNI: NOT_RUN** (mismos límites honestos
  que HDB-304/305: kindnetd/local-path de laboratorio).
- **Registro OCI externo con credenciales: NOT_RUN** — fuente
  y destino son `registry:2` loopback reales (mismo protocolo
  OCI, sin autenticación en este ejercicio).
- **Incidencias de depuración durante el ensayo** (corregidas
  antes de la pasada registrada): la primera corrida destapó
  que `build_kit.py` no pasaba `--pin/--pubkey` a
  `sign_artifacts.py` (la procedencia declaraba
  `public_key_sha256=null` y el verificador la rechazó
  fail-closed: el control funcionó); la segunda, que montar el
  `/tmp` del sandbox en un contenedor rootless está denegado
  (resuelto enviando el kit por stdin). Ambas pasadas
  intermedias quedan fuera de esta evidencia final, como en
  HDB-304/305.
- El digest de imagen/chart cambia entre corridas (metadatos
  de build de Podman/Helm); por eso lo versionado es el
  procedimiento y el recibo de *esta* pasada, no el kit.

## Limpieza (verificada en el recibo y fuera de él)

El runner destruye en `finally`: túneles, `kind delete cluster
--name hdb306`, ambos `podman rm -f` de registros y las
etiquetas locales (`hdb306`); comprobación independiente tras
la pasada: `kind get clusters` sin clústeres y
`podman ps --filter name=hdb306` vacío. El directorio de
trabajo y el kit generado se borran salvo `--keep-kit`; la
copia conservada para inspección de esta pasada quedó fuera
del repo (temporal del host, regenerable con el comando de
arriba) y sus dos directorios de trabajo intermedios se
borraron. La red `kind` de Podman queda en pie a propósito,
compartida con otros ensayos.

## Corrección tras dictamen goldfish (APTO CON SALVEDADES)

Esta corrección se aplica sin re-corrida kind y **sin regenerar
el kit**: los digests de la corrida registrada no cambian (los
23 checks y el lote de arriba siguen intactos; el recibo gana
el campo `correccionTrasDictamenGoldfish`).

1. **Titular «sin red» acotado** (este README, el de la guía del
   kit y el recibo): la garantía de kernel es solo el
   contenedor `--network=none` y cubre la **verificación
   completa** (9 checks); la fase de anfitrión fue «destinos
   loopback/ficheros + proxy muerto, sin namespace de red»
   (`unshare -n` denegado, rc=1 registrado; `kind_create` corre
   antes de las sondas).
2. **Ancla externa de confianza**: `verify_kit.py` acepta
   `--expected-fingerprint <sha256>` (huella del recibo u otro
   canal out-of-band), comparada **antes** que el pin interno
   del kit; sin ella solo hay «consistencia interna, no
   confianza» (declarado en guía y docstring). Ejercicios
   contra la copia conservada del kit (sin regenerarlo):

   ```sh
   # (a) huella correcta del recibo -> PASS (9 checks, anchor=external)
   python3 deploy/disconnected-kit/verify_kit.py --kit <kit-conservado> \
     --expected-fingerprint ac7855cf8f71b9ee572f757f8e25cddbc7a43f664f91c0d55df4bc0203471c8d
   # HDB306-KIT-PASS kit=… checks=9 offline=local-key-verify   (rc=0)
   # (b) huella falsa -> FAIL antes del pin interno
   python3 deploy/disconnected-kit/verify_kit.py --kit <kit-conservado> \
     --expected-fingerprint 0000000000000000000000000000000000000000000000000000000000000000
   # HDB306-KIT-FAIL reason=external-fingerprint-mismatch check=trust_root … (rc=1)
   ```

   (c) Raíz sustituida por completo (par de claves, pin y
   manifiesto re-firmados, kit sintético del test): supera la
   consistencia interna sin ancla y solo la rechaza la huella
   externa — `test_external_anchor_rejects_substituted_root`.
   Batería completa tras la corrección: **11 tests OK**
   (`Ran 11 tests … OK`), incluidos huella correcta
   (`anchor=external`), huella falsa y sustitución completa.
3. **Razones del catálogo**: sobre el kit firmado, un digest de
   catálogo alterado da `digest-mismatch` (el paso de ficheros
   va antes); `catalog-digest-mismatch` exige un manifiesto
   re-firmado sobre el catálogo erróneo y solo lo cubre el test
   unitario (tabla de la guía corregida).
4. **SBOM precisado**: «245 entradas (244 dependencias +
   artefacto binario)» y «subconjunto SPDX-2.3 comprobado por
   el verificador (digest, JSON, `spdxVersion`, paquetes no
   vacíos)», no un SBOM plenamente validado.
5. **`.gitignore` ampliado**: los patrones de kit dejan de
   estar anclados a la raíz (`hodei-boards-kit*/`,
   `hodei-boards-kit*.tar.gz`); verificado con
   `git check-ignore -v` en raíz, subdirectorio y ruta anidada
   (ignora los tres; no ignora la evidencia versionada ni los
   scripts).

## Reversión

```sh
git revert --no-edit <commit-evidencia>
```

Borra el arnés, el recibo, las copias de metadatos, la
configuración kind de laboratorio y este README. No toca
código de producto (los proyectos viven y mueren en el temporal
y en el clúster efímero).
