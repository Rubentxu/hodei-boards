# HDB-304 — Promoción de la edición Kubernetes privada (KUBE-18)

Ensayo en vivo y reproducible sobre un clúster **efímero** kind
`hdb304` (provider Podman), destruido al terminar junto con el
registro local. El runner
[`run_promotion_exercise.py`](run_promotion_exercise.py) ejecuta la
secuencia completa y escribe [`receipt.json`](receipt.json) con los
31 checks (`AC1` y `AC2` en PASS), los comandos exactos, los digests
de imagen y chart, el veredicto positivo de la puerta de promoción
y cada negativo ejecutado con su código de denegación.

La puerta, el recolector de snapshot, la receta Helm/OCI, el ejemplo
Flux y la guía pública del operador viven en
[`deploy/promotion/`](../../deploy/promotion/README.md). Este ensayo
reutiliza sin modificarlos el arnés kind/registry de HDB-297/301 y
el mecanismo de respaldo/restauración de HDB-299
(`deploy/backup-job/`); el ensayo de actualización y vuelta atrás
con fallo controlado es el de HDB-301 y no se reimplementa aquí —
la reversión ejercitada es la de la guía (rollback a la revisión de
instalación y uninstall que conserva los PVC).

## Comando reproducible (sin secretos)

```sh
CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \
  python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
  --receipt target/hdb279-receipt.json
python3 compat/evidence/hdb-304/run_promotion_exercise.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --build-receipt target/hdb279-receipt.json
python3 deploy/promotion/test_check_promotion.py   # 36 casos offline del gate
```

El runner exige `MemAvailable >= 20 GiB` antes de crear el clúster
(en esta pasada: 62 137 736 kB) y construye la imagen **por digest**
en un `registry:2` de laboratorio (loopback en el host, alias
`registry` en la red kind). Nada sale de loopback/red kind.

## Plataforma realmente usada

| Pieza | Valor ejercitado |
| --- | --- |
| kind / nodo | kind v0.33.0, nodo `kindest/node` v1.37.0, containerd 2.3.4, un solo nodo control-plane |
| Provider | Podman (`KIND_EXPERIMENTAL_PROVIDER=podman`) |
| CNI | kindnetd (el de por defecto de kind); acceso del operador por port-forward |
| Volumen | Provisioner local-path de kind (StorageClass `standard`, `rancher.io/local-path`, **no CSI**); claims `ReadWriteOncePod` 1Gi |
| Registro | `registry:2` en la red `kind` con alias `registry` + loopback en el host; imagen por digest vía mirror containerd; chart OCI con `helm push/pull --plain-http` en loopback |
| Namespace | `hdb304-priv` (nuevo), PodSecurity `enforce=restricted` |
| Herramientas | kubectl cliente v1.38.0, helm v4.3.3, podman 6.2.1 (ver `host` en el recibo) |

## Artefactos publicados por digest

| Artefacto | Valor |
| --- | --- |
| Binario build-once (fuente `a0aa65181959…`) | `9ddf4de6054cc7155ace7c287f19a514193237a065bb3f5a1ba06573f5add7ec` |
| Imagen de app (`registry:5000/hodei-boards/image`) | `sha256:3900a33115b31380e89286e5b676de195f9abdef737e9b287bb735c1634abca7` |
| Chart OCI `hodei-boards` versión `0.2.0-rc.1` | `sha256:7478964081bce001b8c39eb80340cbca71ce91af01d3a4ad09115af94c035ce1` |
| Imagen de mantenimiento (`python:3.12-slim` por digest) | `sha256:65372a275caf83b5ec18958dff902c46ee84f8a3199210f158dd160e7d14ba23` |

El árbol ejercitado en la pasada registrada no es exactamente un
commit: HEAD era `a0aa651` (la fuente del binario build-once) con
el árbol sucio al inicio (`gitTreeDirtyAtStart=true` en el recibo,
campo `host`). Las correcciones posteriores del runner y del
recolector se commitearon después como `937ed06` e iban aplicadas
sin commitear durante la pasada: renombraba el atributo
`gate_positive` del runner que colisionaba con el método homónimo,
sembraba el journal de ejecución antes del respaldo, añadía un
reintento de `kind delete` ante un nodo que ignora SIGTERM y
corregía el plural de recurso del recolector (`pvcs` →
`persistentvolumeclaims`). Ninguna de esas correcciones toca
código Rust del producto: el binario es el de `a0aa651` y su
huella es la de la tabla.

El digest del chart coincide en las tres lecturas independientes:
salida de `helm push`, cabecera `Docker-Content-Digest` del
registro y salida de `helm pull` (recibo: `phases.chart_oci`). La
instalación y la mejora tras restaurar se hacen **desde el chart
OCI** (`oci://127.0.0.1:<puerto>/charts/hodei-boards`), no desde el
directorio fuente.

## Secuencia ejercitada (AC1: instalar, recuperar, revertir)

1. **Instalación desde OCI en namespace nuevo** (`hdb304-priv`):
   `helm install … --plain-http --version 0.2.0-rc.1
   --set-string image.digest=sha256:3900a331… --set bootstrap=true`.
   El PVC creado por el chart (`boards-hodei-boards-data`, UID
   `34324289-63ee-48fe-b3fa-4f0904e64fa0`) nace `Bound` con
   `ReadWriteOncePod` y la anotación `helm.sh/resource-policy: keep`.
2. **Siembra confirmada** por túnel: `TASK-1` (201) con criterio,
   evidencia `pass` (`producer=hdb304-exercise`), claim para
   `hdb304-agent` (generación 1) y demo de journal vía CLI en el pod
   (4 operaciones).
3. **Puerta de promoción en vivo** (detalle en la sección
   siguiente): veredicto `PROMOTE` con los dos `NOT_RUN` honestos
   de kind (`csi-driver-not-run`,
   `networkpolicy-enforcement-not-evidenced`).
4. **Recuperación**: escritor parado y verificado sin pods; Job de
   respaldo de HDB-299 → tar `89a13133…ad6592` (5 ficheros, 9114
   bytes, manifiesto verificado en el host, integridad SQLite
   `ok`) cifrado AES-256-GCM en el host (`fe8dee79…`, clave efímera
   nunca enviada al clúster). Restauración a PVC nuevo
   `boards-hodei-boards-data-restored`: el Job repite guardas
   (SHA-256, destino vacío, manifiesto, `integrity_check`) e
   instala (`RESTORE_OK files=5`); la inspección del PVC restaurado
   coincide en hashes de tarea/evidencia y digests del journal.
5. **Reconciliación antes de escribir**: `helm upgrade` desde OCI
   con `persistence.existingClaim=…-data-restored` y
   `bootstrap=false`; por túnel, tarea, evidencia y claim releídos
   sin discrepancias. Solo entonces se acepta escritura: `TASK-2`
   creada (201) y releída.
6. **Reversión**: `helm rollback boards 1 --wait` vuelve a la
   revisión de instalación (claim original, misma imagen por
   digest, contenido verificado) y `helm uninstall boards` retira
   el despliegue conservando ambos PVC ligados con el mismo UID;
   la inspección posterior confirma tarea, evidencia y journal
   intactos en el PVC original.

## Puerta de promoción (AC2: positivo y denegaciones)

La puerta es `deploy/promotion/check_promotion.py` con el snapshot
de `gather_snapshot.py` (Secretos solo por nombre, nunca valores).
Veredicto positivo en vivo: `PROMOTE`, sin fallos, con
`NOT_RUN = [networkpolicy-enforcement-not-evidenced,
csi-driver-not-run]` (kindnetd no aplica NetworkPolicy y
local-path no es CSI: se declara, no se disimula).

Los siete negativos se dividen en dos grupos honestos: **tres
manipularon el clúster** (objeto creado/borrado o sustituido en
vivo, snapshot recogido de ese estado y objeto restaurado o
borrado después) y **cuatro son entradas manipuladas sobre el
snapshot vivo ya recogido** (el clúster no se tocó en esos casos:
cambia un argumento del gate o un fichero de evidencia en el host).

Manipulación **del clúster** (snapshot recogido tras tocarlo):

| Caso | Qué tocó el clúster | Código de denegación |
| --- | --- | --- |
| Credenciales amplias | ClusterRoleBinding real `hdb304-neg-admin` a `cluster-admin` para la SA de la app, creado con `kubectl apply` y borrado tras recoger el snapshot | `broad-credentials-cluster-admin` |
| Política de red ausente | `kubectl delete networkpolicy boards-hodei-boards` en vivo; la política buena se reaplicó desde el chart renderizado | `networkpolicy-missing` |
| Política que no aplica | La NetworkPolicy viva se sustituyó por una con selector `app.kubernetes.io/name=otra-app`; después se reaplicó la buena | `networkpolicy-selector-mismatch` |

Manipulación de **la entrada del gate** (mismo snapshot vivo
recogido sin manipular; el clúster no se tocó):

| Caso | Qué cambió (solo host) | Código de denegación |
| --- | --- | --- |
| Digest distinto | `--expected-image-digest sha256:9999…` falso pasado al gate | `digest-mismatch` |
| Sin evidencia CSI | Gate invocado sin `--csi-evidence` (sin fichero) | `csi-evidence-missing` |
| Evidencia manipulada | Fichero de evidencia con provisioner adulterado a `inventado.example.com` | `csi-evidence-provisioner-mismatch` |
| Evidencia insuficiente | `--strict` (los `NOT_RUN` de enforcement/CSI deniegan) | DENY con `notRunCodes` de arriba |

Los 36 casos offline restantes (etiqueta `:latest`, rol comodín,
lectura de Secretos, token automontado, contenedor privilegiado,
Secret renderizado, ingress/egress abiertos, driver CSI fantasma,
rangos de versión en Flux, …) pasan en
`deploy/promotion/test_check_promotion.py`, invocado también por
el runner (`promotion_gate_unit_tests`).

## Ejemplo Flux fijado

[`flux-pinned.yaml`](flux-pinned.yaml) es la salida de
`render-flux` con los digests de laboratorio de esta pasada:
`OCIRepository` fijado por el digest del chart
(`sha256:74789640…`), `HelmRelease` con versión exacta
`0.2.0-rc.1` e imagen por digest `sha256:3900a331…`, sin rangos ni
etiquetas. El namespace y el host `registry:5000`/loopback son los
de laboratorio; en un clúster real se renderiza con el destino
autorizado (guía, paso 8). `kubectl apply --dry-run=client
--validate=false` devuelve rc=1 por ausencia de CRDs de Flux en
kind (`no matches for kind "HelmRelease" … ensure CRDs are
installed first`): la reconciliación real es `NOT_RUN` (abajo).

## Limpieza (verificada en el recibo y fuera de él)

El runner destruye en `finally`: `kind delete cluster --name
hdb304` (con un reintento si el nodo ignora SIGTERM), `podman rm -f
hdb304-registry`, los tags locales de app y mantenimiento, y su
directorio de trabajo (tar en claro, cifrado y clave efímera).
Comprobación independiente tras la pasada: `kind get clusters` sin
ningún clúster y `podman ps --filter name=hdb304` vacío; la red
`kind` de Podman queda en pie a propósito con 0 contenedores
adjuntos.

## NOT_RUN y limitaciones monousuario

- **Registro OCI externo (destino autorizado con credenciales):
  NOT_RUN** — solo registry local de laboratorio, como en 301.
- **Reconciliación Flux real: NOT_RUN** — sin controladores de Flux
  instalados; solo manifiesto fijado y dry-run de cliente.
- **Aplicación de NetworkPolicy por el CNI: NOT_RUN** — kindnetd no
  la aplica; la puerta verifica la política estructuralmente y
  `--strict` deniega hasta evidenciar un CNI que la aplique.
- **Driver CSI real con `ReadWriteOncePod` (NodePublish):
  NOT_RUN** — local-path de kind verificado como provisioner, no
  como CSI; la puerta exige evidencia que coincida con el
  snapshot y deniega sin ella.
- **Cifrado dentro del Job: NOT_RUN** — host, AES-256-GCM (misma
  frontera que HDB-299).
- **Limitaciones monousuario** (detalle en la guía,
  `deploy/promotion/README.md`): un solo escritor y sin HA, un
  actor local sin puerta de autorización (eso es el perfil de
  equipo), un único PVC sin replicación cuya recuperación depende
  del respaldo del operador, registro de laboratorio local, acceso
  solo por port-forward y sin operador propio (Helm/Flux +
  Job de mantenimiento).

Incidencias de depuración durante el ensayo (corregidas antes de
la pasada registrada): colisión atributo/método en el runner,
plural de recurso `pvcs` inexistente en el recolector, siembra del
journal previa al respaldo y reintento de `kind delete` ante un
nodo que ignora SIGTERM.
