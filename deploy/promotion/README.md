# Promoción de la edición Kubernetes privada (HDB-304)

Guía pública, ejecutable sin contexto previo, para promover la
edición **privada** de Hodei Boards en un clúster Kubernetes: imagen
publicada por digest, chart Helm publicado como artefacto OCI,
instalación en un namespace nuevo, comprobación de recuperación
(respaldo y restauración a un PVC nuevo), puerta de promoción
automática que deniega los casos inseguros, ejemplo Flux fijado y
reversión sin pérdida de datos.

El alcance es el perfil privado del chart
([`deploy/helm/hodei-boards/`](../helm/hodei-boards/)): un solo
escritor, imagen fijada por digest, volumen retenido y acceso del
operador por `kubectl port-forward`. El perfil de equipo es otra
puerta (HDB-305) y no se promueve aquí.

## Limitaciones del entorno monousuario

Declaradas antes de empezar, porque condicionan cada paso:

- **Un solo escritor**: `replicaCount` es 1 y la estrategia es
  `Recreate`. No hay alta disponibilidad ni reparto entre nodos.
- **Un solo usuario/actor**: el perfil privado es local y monoactor;
  no monta secretos ni puerta de autorización (eso es el perfil de
  equipo). Quien llega por el túnel del operador es el operador.
- **Un PVC único** `ReadWriteOncePod` en `/var/lib/hodei-boards`,
  retenido tras desinstalar (`helm.sh/resource-policy: keep`).
  Sin replicación: la recuperación depende del respaldo que el
  operador haga y guarde fuera del clúster.
- **Sin operador de Kubernetes propio**: la reconciliación la hacen
  Helm (o Flux con sus controladores instalados por el operador) y
  el Job de mantenimiento de `deploy/backup-job/`.
- **El registro de laboratorio es local**: el ejercicio publicado
  usa un `registry:2` en loopback/red kind. Publicar en un registro
  externo exige un destino autorizado expreso con credenciales del
  operador; ese paso es `NOT_RUN` en la evidencia y aquí se escribe
  con variables (`<registry>`), nunca con secretos versionados.
- **La red la restringe la política, el CNI decide si la aplica**:
  el chart renderiza una `NetworkPolicy` que denega entrada y
  salida. kindnetd (el CNI de kind) **no** aplica NetworkPolicy:
  en kind la política queda verificada estructuralmente y su
  aplicación es `NOT_RUN`. En un clúster real exige un CNI que la
  aplique (Cilium, Calico, …) y evidencia de ello.
- **El almacenamiento de laboratorio no es CSI**: kind trae el
  provisioner local-path (`rancher.io/local-path`), no un driver
  CSI. El claim `ReadWriteOncePod` funciona vía binder del
  scheduler; la exclusión de escritor único en el driver
  (`NodePublish`) es `NOT_RUN`. En un clúster real la evidencia CSI
  debe nombrar el driver presente (la puerta lo comprueba).
- **Acceso solo por túnel**: sin Ingress ni Service público por
  construcción; `kubectl port-forward` desde el host del operador.

## Prerrequisitos

- `helm` v4, `kubectl`, `podman` (o docker) y, para el laboratorio,
  `kind` con provider Podman. Versiones ejercitadas en la evidencia:
  helm v4.3.3, kubectl v1.38.0, kind v0.33.0, podman 6.2.1.
- `python3` (la puerta y el recolector usan solo biblioteca
  estándar; el render YAML de la puerta usa PyYAML si está, o JSON).
- Un registro OCI donde publicar imagen y chart (en el laboratorio,
  el `registry:2` local del ejercicio), o acceso de solo lectura
  más push autorizado a uno externo.
- Memoria libre: antes de construir, `free -h` debe mostrar
  `MemAvailable >= 20 GiB`. La construcción Rust va con `-j2`.

Todos los comandos van sin secretos: ningún valor sensible se
versiona ni se imprime. Las credenciales de un registro externo, si
las hay, las gestiona el operador con su flujo habitual
(`podman login` / `helm registry login`) fuera de esta guía.

## Paso 0 — Binario build-once

```sh
free -h   # exige MemAvailable >= 20 GiB
CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \
  python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
  --receipt target/hdb279-receipt.json
```

## Paso 1 — Imagen de la aplicación, publicada por digest

Una sola definición de imagen (`deploy/oci/Dockerfile`, HDB-285).
Se construye desde el binario build-once, sin recompilar:

```sh
stage=$(mktemp -d)
cp target/x86_64-unknown-linux-gnu/release/hodei-boards "$stage/hodei-boards"
cp deploy/oci/entrypoint.sh LICENSE "$stage/"
cp crates/hodei-boards/assets/web/NOTICE.md "$stage/NOTICE-web.md"
cp crates/hodei-boards/assets/web/Geist-OFL.txt "$stage/"
podman build -f deploy/oci/Dockerfile -t hodei-boards:0.1.0 "$stage"

REGISTRY='<registro-autorizado>'          # p. ej. el registry:2 del laboratorio
podman tag hodei-boards:0.1.0 "$REGISTRY/hodei-boards/image:0.1.0"
podman push "$REGISTRY/hodei-boards/image:0.1.0"
IMAGE_DIGEST=$(podman inspect --format '{{index .RepoDigests 0}}' \
  "$REGISTRY/hodei-boards/image:0.1.0" | sed 's/.*@//')
echo "IMAGE_DIGEST=$IMAGE_DIGEST"          # sha256:<64 hex>; esto es lo que promueve
```

La etiqueta `0.1.0` solo nombra el push. En Helm y en Flux va
siempre `repository@IMAGE_DIGEST`; `:latest` (o cualquier etiqueta
suelta) lo rechaza la puerta de promoción.

## Paso 2 — Chart Helm como artefacto OCI

```sh
CHART_VERSION=$(python3 -c \
  "import re;print(re.search(r'^version:\s*(\S+)', open('deploy/helm/hodei-boards/Chart.yaml').read(), re.M).group(1))")
helm package deploy/helm/hodei-boards --destination "$stage/charts"
helm push "$stage/charts/hodei-boards-$CHART_VERSION.tgz" "oci://$REGISTRY/charts"
helm pull "oci://$REGISTRY/charts/hodei-boards" --version "$CHART_VERSION" \
  --destination "$stage/pulled"
```

El digest del artefacto OCI del chart (el que fija Flux y audita la
puerta) se lee del registro, por ejemplo:

```sh
curl -fsSI "https://$REGISTRY/v2/charts/hodei-boards/manifests/$CHART_VERSION" \
  -H 'Accept: application/vnd.oci.image.manifest.v1+json' | \
  grep -i docker-content-digest
CHART_DIGEST='sha256:<64 hex leido del registro>'
```

En el laboratorio (HTTP en loopback) el mismo GET va a
`http://127.0.0.1:<puerto>/v2/...`. Publicar en un registro externo
sin destino autorizado es `NOT_RUN`: no se simula éxito.

## Paso 3 — Render previo desde el chart OCI

```sh
NS='boards-priv'   # namespace nuevo de esta promoción (pasos 4-9)
helm template boards "$stage/pulled/hodei-boards-$CHART_VERSION.tgz" \
  --namespace "$NS" \
  --set image.repository="$REGISTRY/hodei-boards/image" \
  --set-string image.digest="$IMAGE_DIGEST" \
  --set bootstrap=true > /tmp/hodei-boards-rendered.yaml
python3 deploy/helm/validate_chart.py   # lint estricto y rechazos de perfil
```

## Paso 4 — Instalación en un namespace nuevo

```sh
NS='boards-priv'
kubectl create namespace "$NS"
kubectl label namespace "$NS" \
  pod-security.kubernetes.io/enforce=restricted \
  pod-security.kubernetes.io/audit=restricted \
  pod-security.kubernetes.io/warn=restricted
helm install boards "oci://$REGISTRY/charts/hodei-boards" \
  --version "$CHART_VERSION" --namespace "$NS" \
  --set image.repository="$REGISTRY/hodei-boards/image" \
  --set-string image.digest="$IMAGE_DIGEST" \
  --set bootstrap=true --wait --timeout=300s
```

`bootstrap=true` solo en la primera instalación sobre un volumen
vacío. En el laboratorio kind, el nodo resuelve el registro por el
mirror `registry:5000` de la configuración kind versionada en la
evidencia (`compat/evidence/hdb-304/kind-config.yaml`); en un
clúster real el registro debe ser alcanzable desde los nodos.

## Paso 5 — Comprobar el servicio

```sh
kubectl -n "$NS" get pods,svc,networkpolicy,pvc
kubectl -n "$NS" port-forward svc/boards-hodei-boards 6420:6420 &
curl -fsS http://127.0.0.1:6420/readyz
curl -fsS http://127.0.0.1:6420/api/capabilities
curl -fsS -X POST http://127.0.0.1:6420/api/tasks \
  -H 'Content-Type: application/json' \
  -d '{"title":"tarea de comprobacion","description":"semilla del operador"}'
```

Anota el `id` devuelto: es la escritura confirmada que la
recuperación debe conservar.

## Paso 6 — Comprobar la recuperación (respaldo → PVC nuevo)

El mecanismo es el Job de mantenimiento de
[`deploy/backup-job/`](../backup-job/README.md) (pasos 1–6 allí):
escritor parado y verificado sin pods, respaldo con manifiesto y
SHA-256, restauración que repite las guardas antes de instalar
nada, y reconciliación por la API antes de aceptar escritores.
Resumen operativo:

```sh
kubectl -n "$NS" scale deployment/boards-hodei-boards --replicas=0
kubectl -n "$NS" get pods   # debe quedar sin el pod de la app
# Respaldo y restauración: sigue deploy/backup-job/README.md
# (Job con claim en solo lectura; la copia sale por kubectl exec;
#  cifrala en el host y guarda la clave fuera del clúster).
```

PVC nuevo para la restauración (misma clase que verificó el paso
de promoción; en kind, `standard`):

```yaml
apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: boards-hodei-boards-data-restored
spec:
  accessModes: ["ReadWriteOncePod"]
  storageClassName: standard
  resources:
    requests:
      storage: 1Gi
```

```sh
kubectl -n "$NS" apply -f restored-pvc.yaml
helm upgrade boards "oci://$REGISTRY/charts/hodei-boards" \
  --version "$CHART_VERSION" --namespace "$NS" \
  --set image.repository="$REGISTRY/hodei-boards/image" \
  --set-string image.digest="$IMAGE_DIGEST" \
  --set persistence.existingClaim=boards-hodei-boards-data-restored \
  --set bootstrap=false --wait --timeout=300s
kubectl -n "$NS" port-forward svc/boards-hodei-boards 6420:6420 &
curl -fsS "http://127.0.0.1:6420/api/tasks/<id-anotado-en-el-paso-5>"
```

Solo cuando la tarea releída coincide (título, descripción,
estado) se acepta una escritura nueva sobre el volumen restaurado.

## Paso 7 — Puerta de promoción (gate)

Con la aplicación instalada y el PVC ligado, el recolector lee el
clúster (sin valores de Secretos: solo nombres) y deriva la
evidencia de almacenamiento observada:

```sh
python3 deploy/promotion/gather_snapshot.py \
  --namespace "$NS" --claim boards-hodei-boards-data \
  --out /tmp/hodei-boards-snapshot.json \
  --csi-evidence-out /tmp/hodei-boards-csi-evidence.json

python3 deploy/promotion/check_promotion.py check \
  --rendered /tmp/hodei-boards-rendered.yaml \
  --cluster /tmp/hodei-boards-snapshot.json \
  --csi-evidence /tmp/hodei-boards-csi-evidence.json \
  --namespace "$NS" \
  --expected-image-repository "$REGISTRY/hodei-boards/image" \
  --expected-image-digest "$IMAGE_DIGEST" \
  --expected-chart-digest "$CHART_DIGEST" \
  --observed-chart-digest "$CHART_DIGEST"
```

Salida esperada: `"verdict": "PROMOTE"` (exit 0). En kind el
veredicto trae dos `NOT_RUN` honestos, no fallos:
`networkpolicy-enforcement-not-evidenced` (kindnetd no aplica la
política) y `csi-driver-not-run` (local-path no es CSI). Con
`--strict` esos `NOT_RUN` deniegan: en un clúster real, promueve
solo con CNI que evidencie aplicación y driver CSI presente.

Denegaciones (`"verdict": "DENY"`, exit 1) y su código:

| Caso | Código |
| --- | --- |
| Digest de imagen distinto del esperado | `digest-mismatch` |
| Imagen por etiqueta (`:latest`, `:<tag>@digest`) | `image-not-pinned-by-digest` |
| Digest del chart OCI distinto | `chart-digest-mismatch` |
| `cluster-admin` ligado a la ServiceAccount de la app | `broad-credentials-cluster-admin` |
| Bindings cluster-wide, comodines RBAC o lectura de Secretos | `broad-credentials-*` |
| Token de ServiceAccount automontado | `sa-token-automount-not-disabled` |
| Contenedor privilegiado o uid 0 | `privileged-container` |
| Secret renderizado o montaje de Secret inesperado | `rendered-secret-present`, `unexpected-secret-mount` |
| Sin NetworkPolicy en el namespace | `networkpolicy-missing` |
| NetworkPolicy que no selecciona los pods | `networkpolicy-selector-mismatch` |
| Ingress/egress abiertos en la política | `networkpolicy-ingress-open`, `networkpolicy-egress-open` |
| Sin evidencia de almacenamiento/CSI | `csi-evidence-missing` |
| Provisioner o PVC de la evidencia no coinciden con el clúster | `csi-evidence-provisioner-mismatch`, `csi-evidence-pvc-mismatch` |

Tests offline de cada código:
`python3 deploy/promotion/test_check_promotion.py`.

## Paso 8 — Ejemplo Flux fijado

```sh
python3 deploy/promotion/check_promotion.py render-flux \
  --template deploy/promotion/flux/helmrelease.yaml \
  --output /tmp/hodei-boards-flux.yaml \
  --namespace "$NS" \
  --chart-url "oci://$REGISTRY/charts" \
  --chart-version "$CHART_VERSION" \
  --chart-digest "$CHART_DIGEST" \
  --image-repository "$REGISTRY/hodei-boards/image" \
  --image-digest "$IMAGE_DIGEST" \
  --storage-class standard
kubectl apply -f /tmp/hodei-boards-flux.yaml
```

El `OCIRepository` fija el artefacto del chart por digest y el
`HelmRelease` fija versión exacta e imagen por digest: ningún
rango flotante (`*`, `^`, `>=`) ni etiqueta pasa el renderizador.
Añade `--bootstrap` solo para la primera reconciliación sobre un
volumen vacío. Sin controladores de Flux instalados en el clúster
la reconciliación real es `NOT_RUN` (en la evidencia: sin
controladores en kind; solo se verifica el manifiesto fijado).

## Paso 9 — Revertir

Vuelta atrás a la revisión anterior de Helm (la imagen vuelve al
digest de aquella revisión; el volumen no se recrea):

```sh
helm history boards -n "$NS"
helm rollback boards <revision> -n "$NS" --wait --timeout=300s
kubectl -n "$NS" rollout status deployment/boards-hodei-boards
```

Retirar la instalación sin destruir datos:

```sh
helm uninstall boards -n "$NS"
kubectl -n "$NS" get pvc boards-hodei-boards-data   # sigue Bound (keep)
```

El chart crea su PVC con `helm.sh/resource-policy: keep`: al
desinstalar, el despliegue desaparece y el claim con los datos
permanece ligado. Borrar el PVC (y el volumen) es un paso manual
del operador, deliberadamente fuera de Helm. Para volver a
instalar sobre esos datos: mismo chart y digest con
`--set persistence.existingClaim=<claim> --set bootstrap=false`.

## Evidencia

El ejercicio reproducible completo (kind efímero, registro local,
chart e imagen por digest, gate positivo y negativos en vivo,
recuperación y reversión, limpieza) está en
[`compat/evidence/hdb-304/`](../../compat/evidence/hdb-304/).
