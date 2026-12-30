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
  salida. Que el CNI la aplique se prueba con **tráfico real**
  (sonda contra un listener seleccionado por la política), no por
  el nombre del CNI: sin esa evidencia la aplicación es `NOT_RUN`
  aunque la política sea estructuralmente correcta. En el
  ejercicio HDB-337 (kind v0.33.0) la sonda fue denegada en los 30
  intentos. En un clúster real exige un CNI que la
  aplique (Cilium, Calico, …) y **evidencia de tráfico real
  denegado** contra ese clúster: desde HDB-337 el gate nunca da
  PASS por el nombre del CNI o de su DaemonSet; sin sonda de
  tráfico denegado el chequeo es `NOT_RUN` y `--strict` deniega.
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

**Una única sesión de shell.** Los pasos comparten variables de
entorno (`$stage`, `$REGISTRY`, `$CHART_VERSION`, `$IMAGE_DIGEST`,
`$CHART_DIGEST_PUSHED`, `$CHART_DIGEST_OBSERVED`, `$NS`,
`$MAINT_IMAGE`, `$HOST_BACKUP_DIR`): ejecútalos en orden en la
misma terminal. Si cierras la terminal o abres otra, reexporta
antes los valores que te queden (los imprime cada paso que los
crea) o repite el paso que los define. Los `port-forward` en
segundo plano son trabajos de esa misma shell (`jobs`, `kill %1`).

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
CHART_DIGEST_PUSHED=$(helm push "$stage/charts/hodei-boards-$CHART_VERSION.tgz" \
  "oci://$REGISTRY/charts" | sed -n 's/^Digest:[[:space:]]*//p')
echo "CHART_DIGEST_PUSHED=$CHART_DIGEST_PUSHED"   # el que devolvió el push
mkdir -p "$stage/pulled"
helm pull "oci://$REGISTRY/charts/hodei-boards" --version "$CHART_VERSION" \
  --destination "$stage/pulled"
```

El digest del artefacto OCI del chart (el que fija Flux y audita la
puerta) se lee **del registro en una petición independiente**, en
una variable distinta de la del push. Desde HDB-337 la puerta ya
no acepta ese valor del llamante en modo normal: el Paso 7 pasa
`--chart-manifest-url` y **el gate deriva el digest observado del
propio registro** (GET del manifiesto: SHA-256 sobre el **cuerpo**
servido, con la cabecera `Docker-Content-Digest` —si viene—
debiendo coincidir; sin fallback a cabecera). La lectura siguiente queda como
diagnóstico del operador y contraste, no como entrada del gate:

```sh
CHART_DIGEST_OBSERVED=$(curl -fsSI \
  "https://$REGISTRY/v2/charts/hodei-boards/manifests/$CHART_VERSION" \
  -H 'Accept: application/vnd.oci.image.manifest.v1+json' \
  | grep -i '^docker-content-digest:' | awk '{print $2}' | tr -d '\r')
echo "CHART_DIGEST_OBSERVED=$CHART_DIGEST_OBSERVED"  # debe igualar al del push
[ "$CHART_DIGEST_PUSHED" = "$CHART_DIGEST_OBSERVED" ] || echo "OJO: difieren"
```

En el laboratorio (HTTP en loopback) el mismo GET va a
`http://127.0.0.1:<puerto>/v2/...` y Helm usa `--plain-http`.
Publicar en un registro externo sin destino autorizado es
`NOT_RUN`: no se simula éxito.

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
[`deploy/backup-job/`](../backup-job/README.md): escritor parado y
verificado sin pods, respaldo con manifiesto y SHA-256,
restauración que repite las guardas antes de instalar nada, y
reconciliación por la API antes de aceptar escritores. Los comandos
siguen son autosuficientes y son los mismos pasos que ejecuta el
runner de la evidencia
(`compat/evidence/hdb-304/run_promotion_exercise.py`:
`backup_phase`, `host_verify_and_encrypt`, `restore_to_new_pvc`),
con el manifiesto de
[`deploy/backup-job/volume-jobs.yaml`](../backup-job/volume-jobs.yaml)
y su payload `volume_job.py`.

Imagen de mantenimiento publicada por digest (es la
`python:3.12-slim` con `sqlite3`, igual que en HDB-299):

```sh
podman pull docker.io/library/python:3.12-slim
podman tag docker.io/library/python:3.12-slim \
  "$REGISTRY/hodei-boards/maintenance:3.12-slim"
podman push "$REGISTRY/hodei-boards/maintenance:3.12-slim"
MAINT_DIGEST=$(podman inspect --format '{{index .RepoDigests 0}}' \
  "$REGISTRY/hodei-boards/maintenance:3.12-slim" | sed 's/.*@//')
export MAINT_IMAGE="$REGISTRY/hodei-boards/maintenance@$MAINT_DIGEST"
echo "MAINT_IMAGE=$MAINT_IMAGE"
```

(En el laboratorio kind, la referencia visible desde los nodos es
la del mirror `registry:5000/…` de la configuración kind; en un
clúster real, la `$REGISTRY/…` alcanzable desde los nodos.)

Parar el escritor y verificar que no queda ningún pod suyo:

```sh
kill %1 2>/dev/null || true   # el port-forward del Paso 5, si sigue abierto
kubectl -n "$NS" scale deployment/boards-hodei-boards --replicas=0
for i in $(seq 1 80); do
  [ -z "$(kubectl -n "$NS" get pods \
    -l app.kubernetes.io/name=hodei-boards,app.kubernetes.io/instance=boards \
    -o name 2>/dev/null)" ] && break
  sleep 3
done
kubectl -n "$NS" get pods   # sin el pod de la app antes de seguir
```

El payload llega al Job por un ConfigMap fijo; el render sustituye
los tokens del manifiesto sin dejar ninguno vivo (función de esta
sesión, igual que el render del runner):

```sh
kubectl -n "$NS" delete configmap hdb299-volume-job-scripts \
  --ignore-not-found=true
kubectl -n "$NS" create configmap hdb299-volume-job-scripts \
  --from-file=volume_job.py=deploy/backup-job/volume_job.py

render_job() { # $1=nombre $2=claim $3=readOnly(true|false) $4=args JSON $5=sha esperado $6=salida
  python3 - "$1" "$2" "$3" "$4" "$5" "$6" <<'PY'
import os, pathlib, re, sys
name, claim, read_only, args_json, expected, out = sys.argv[1:7]
text = pathlib.Path("deploy/backup-job/volume-jobs.yaml").read_text()
text = (text.replace("__JOB_NAME__", name)
        .replace("__IMAGE__", os.environ["MAINT_IMAGE"])
        .replace("__ARGS_JSON__", args_json)
        .replace("__CLAIM__", claim)
        .replace("__DATA_READ_ONLY__", read_only)
        .replace("__EXPECTED_SHA256__", expected))
leftovers = re.findall(r"__[A-Z0-9_]+__", text)
assert not leftovers, f"tokens sin sustituir: {leftovers}"
pathlib.Path(out).write_text(text)
PY
}
```

Respaldo: Job con el claim en solo lectura; anuncia
`BACKUP_READY sha256=…`, deja el tar en su scratch y espera la
marca de liberación. La copia sale por `kubectl exec` al host y su
SHA-256 debe coincidir con el anunciado antes de liberar al Job:

```sh
BACKUP_JOB=hodei-boards-backup
ORIG_CLAIM=boards-hodei-boards-data
render_job "$BACKUP_JOB" "$ORIG_CLAIM" true \
  '["--mode","backup","--src","/data","--scratch","/scratch"]' "" \
  "$stage/backup-job.yaml"
kubectl -n "$NS" apply -f "$stage/backup-job.yaml"
BACKUP_POD=""
for i in $(seq 1 100); do
  BACKUP_POD=$(kubectl -n "$NS" get pod -l "job-name=$BACKUP_JOB" \
    -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)
  [ -n "$BACKUP_POD" ] && break; sleep 3
done
TAR_SHA=""
for i in $(seq 1 100); do
  TAR_SHA=$(kubectl -n "$NS" logs "pod/$BACKUP_POD" 2>/dev/null \
    | sed -n 's/.*sha256=\([0-9a-f]\{64\}\).*/\1/p' | tail -1)
  [ -n "$TAR_SHA" ] && break; sleep 3
done
echo "TAR_SHA=$TAR_SHA"
# Si queda vacío, diagnostica antes de seguir:
#   kubectl -n "$NS" logs "pod/$BACKUP_POD"
#   kubectl -n "$NS" describe "pod/$BACKUP_POD"
HOST_BACKUP_DIR=$(mktemp -d); chmod 700 "$HOST_BACKUP_DIR"
kubectl -n "$NS" exec "pod/$BACKUP_POD" -- python3 -c \
  "import sys;sys.stdout.buffer.write(open('/scratch/backup.tar.gz','rb').read())" \
  > "$HOST_BACKUP_DIR/backup.tar.gz"
kubectl -n "$NS" exec "pod/$BACKUP_POD" -- python3 -c \
  "import sys;sys.stdout.buffer.write(open('/scratch/backup-summary.json','rb').read())" \
  > "$HOST_BACKUP_DIR/backup-summary.json"
[ "$(sha256sum "$HOST_BACKUP_DIR/backup.tar.gz" | awk '{print $1}')" = "$TAR_SHA" ] \
  && echo "tar verificado contra el BACKUP_READY anunciado"
kubectl -n "$NS" exec "pod/$BACKUP_POD" -- python3 -c \
  "import pathlib;pathlib.Path('/scratch/.release').touch(exist_ok=True)"
kubectl -n "$NS" wait --for=condition=complete "job/$BACKUP_JOB" --timeout=300s
kubectl -n "$NS" delete job "$BACKUP_JOB"
```

Verificación en el host y cifrado (fuera del Job: la imagen de
mantenimiento no trae `cryptography` ni AEAD vía `openssl enc`; si
el python del host no lo trae, este subpaso queda `NOT_RUN` y no se
finge cifrado en el Job). La clave se genera en el host, queda solo
en `$HOST_BACKUP_DIR/backup.key` (0600, nunca en el clúster ni en
el repo) y el `AAD` debe ser el mismo al cifrar y al descifrar:

```sh
python3 - "$HOST_BACKUP_DIR" "$TAR_SHA" <<'PY'
import hashlib, importlib.util, os, pathlib, sys, tarfile
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
host_dir = pathlib.Path(sys.argv[1]); tar_sha = sys.argv[2]
spec = importlib.util.spec_from_file_location(
    "volume_job", "deploy/backup-job/volume_job.py")
vj = importlib.util.module_from_spec(spec); spec.loader.exec_module(vj)
staging = host_dir / "staging"; staging.mkdir(exist_ok=True)
data = (host_dir / "backup.tar.gz").read_bytes()
assert hashlib.sha256(data).hexdigest() == tar_sha, "sha256 del tar"
import io
with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
    tar.extractall(staging, filter="data")
manifest = vj.verify_manifest(staging)
assert vj.sqlite_integrity(staging / vj.DB_REL) == "ok", "integrity SQLite"
key = os.urandom(32)
(host_dir / "backup.key").write_bytes(key)
os.chmod(host_dir / "backup.key", 0o600)
nonce = os.urandom(12)
enc = nonce + AESGCM(key).encrypt(nonce, data, b"hdb299-backup-v1")
(host_dir / "backup.tar.gz.enc").write_bytes(enc)
print("manifest files:", len(manifest["files"]))
print("ciphertext sha256:", hashlib.sha256(enc).hexdigest(), "bytes:", len(enc))
print("key fingerprint sha256:", hashlib.sha256(key).hexdigest())
PY
```

PVC nuevo para la restauración (misma clase que verificó la
puerta; en kind, `standard`). El fichero se escribe en esta sesión
antes de aplicarlo:

```sh
cat > "$stage/restored-pvc.yaml" <<'YAML'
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
YAML
kubectl -n "$NS" apply -f "$stage/restored-pvc.yaml"
```

Descifrado en el host: la etiqueta GCM y el SHA-256 esperado se
verifican antes de que nada entre en el clúster:

```sh
python3 - "$HOST_BACKUP_DIR" "$TAR_SHA" <<'PY'
import hashlib, pathlib, sys
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
host_dir = pathlib.Path(sys.argv[1])
enc = (host_dir / "backup.tar.gz.enc").read_bytes()
plain = AESGCM((host_dir / "backup.key").read_bytes()).decrypt(
    enc[:12], enc[12:], b"hdb299-backup-v1")
assert hashlib.sha256(plain).hexdigest() == sys.argv[2], \
    "sha256 del tar tras descifrar"
(host_dir / "backup.tar.gz.plain").write_bytes(plain)
print("descifrado verificado; tar sha256:", sys.argv[2])
PY
```

Restauración: el Job repite dentro del pod las mismas guardas
(SHA-256 del tar entrante contra el esperado, destino vacío,
manifiesto e `integrity_check`) y solo instala si pasan
(`RESTORE_OK`). El tar entra por stdin de `kubectl exec`:

```sh
RESTORED_CLAIM=boards-hodei-boards-data-restored
RESTORE_JOB=hodei-boards-restore
render_job "$RESTORE_JOB" "$RESTORED_CLAIM" false \
  '["--mode","restore","--dst","/data","--scratch","/scratch"]' \
  "$TAR_SHA" "$stage/restore-job.yaml"
kubectl -n "$NS" apply -f "$stage/restore-job.yaml"
RESTORE_POD=""
for i in $(seq 1 100); do
  RESTORE_POD=$(kubectl -n "$NS" get pod -l "job-name=$RESTORE_JOB" \
    -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)
  [ -n "$RESTORE_POD" ] && break; sleep 3
done
kubectl -n "$NS" exec -i "pod/$RESTORE_POD" -- python3 -c \
  "import pathlib,sys;pathlib.Path('/scratch').mkdir(parents=True,exist_ok=True);open('/scratch/incoming.tar.gz','wb').write(sys.stdin.buffer.read())" \
  < "$HOST_BACKUP_DIR/backup.tar.gz.plain"
kubectl -n "$NS" exec "pod/$RESTORE_POD" -- python3 -c \
  "import pathlib;pathlib.Path('/scratch/.incoming-ready').touch(exist_ok=True)"
for i in $(seq 1 100); do
  kubectl -n "$NS" logs "pod/$RESTORE_POD" 2>/dev/null \
    | grep -q 'RESTORE_OK' && break
  sleep 3
done
kubectl -n "$NS" wait --for=condition=complete "job/$RESTORE_JOB" --timeout=300s
kubectl -n "$NS" delete job "$RESTORE_JOB"
```

Inspección del PVC restaurado antes de montar la app: cada
fichero del manifiesto del respaldo debe coincidir en el PVC
destino y el journal debe pasar `integrity_check`:

```sh
INSPECT_JOB=hodei-boards-inspect-restored
render_job "$INSPECT_JOB" "$RESTORED_CLAIM" true \
  '["--mode","inspect","--src","/data","--scratch","/scratch"]' "" \
  "$stage/inspect-job.yaml"
kubectl -n "$NS" apply -f "$stage/inspect-job.yaml"
INSPECT_POD=""
for i in $(seq 1 100); do
  INSPECT_POD=$(kubectl -n "$NS" get pod -l "job-name=$INSPECT_JOB" \
    -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)
  [ -n "$INSPECT_POD" ] && break; sleep 3
done
for i in $(seq 1 100); do
  kubectl -n "$NS" logs "pod/$INSPECT_POD" 2>/dev/null \
    | grep -q 'INSPECT_READY' && break
  sleep 3
done
kubectl -n "$NS" exec "pod/$INSPECT_POD" -- python3 -c \
  "import sys;sys.stdout.buffer.write(open('/scratch/inspect.json','rb').read())" \
  > "$HOST_BACKUP_DIR/inspect-restored.json"
kubectl -n "$NS" exec "pod/$INSPECT_POD" -- python3 -c \
  "import pathlib;pathlib.Path('/scratch/.release').touch(exist_ok=True)"
kubectl -n "$NS" wait --for=condition=complete "job/$INSPECT_JOB" --timeout=300s
kubectl -n "$NS" delete job "$INSPECT_JOB"
python3 - "$HOST_BACKUP_DIR" <<'PY'
import json, pathlib, sys
host_dir = pathlib.Path(sys.argv[1])
insp = json.loads((host_dir / "inspect-restored.json").read_text())
manifest = json.loads((host_dir / "staging" / "MANIFEST.json").read_text())
insp_files = {f["path"]: f["sha256"] for f in insp["files"]}
man_files = {f["path"]: f["sha256"] for f in manifest["files"]}
print("integrity_check:", insp["journal"]["integrity_check"])
print("todos los ficheros del manifiesto coinciden:",
      all(insp_files.get(p) == s for p, s in man_files.items()))
print("sin -wal/-shm:", not any(p.endswith(("-wal", "-shm")) for p in insp_files))
PY
```

Solo con esa inspección en verde se despliega sobre el claim
restaurado y se reconcilia por la API antes de escribir:

```sh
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
  --expected-chart-digest "$CHART_DIGEST_PUSHED" \
  --chart-manifest-url "https://$REGISTRY/v2/charts/hodei-boards/manifests/$CHART_VERSION"
```

(En el laboratorio HTTP en loopback la URL es
`http://127.0.0.1:<puerto>/v2/charts/hodei-boards/manifests/$CHART_VERSION`.)

El digest de chart **esperado** es el que devolvió `helm push` en
el Paso 2 (`$CHART_DIGEST_PUSHED`). El **observado** lo deriva el
propio gate del registro con `--chart-manifest-url` (GET del
manifiesto y SHA-256 sobre los bytes servidos; si el registro
envía `Docker-Content-Digest`, cabecera y cuerpo deben coincidir,
así un registro falso no puede afirmar el digest esperado solo en
la cabecera): desde HDB-337 el modo
normal **no acepta** `--observed-chart-digest` del llamante
(`chart-digest-not-derived`), porque pasar la misma variable a
ambos lados hacía la comparación tautológica. La lectura
`$CHART_DIGEST_OBSERVED` del Paso 2 queda como diagnóstico.

**Flags esperados obligatorios (HDB-337).** En modo normal el gate
deniega si falta `--expected-image-repository`,
`--expected-image-digest` o `--expected-chart-digest`
(`expected-image-*-missing`, `expected-chart-digest-missing`):
sin valor esperado no hay verificación que valga. El único modo
que puede omitirlos es `--lab-mode` **explícito**, pensado para
laboratorio: queda registrado en el veredicto (`"labMode": true`,
chequeo `lab-mode-explicit` en `NOT_RUN` y veredicto
**`PROMOTE-LAB`**), nunca promueve en silencio, y con `--strict`
deniega. **Advertencia para consumidores**: un consumidor que solo
mire el rc o que busque la subcadena `PROMOTE` debe rechazar
`labMode=true` / `PROMOTE-LAB` para una promoción real — el rc es
0 en laboratorio a propósito, y solo la comparación exacta
`verdict == "PROMOTE"` (con `labMode == false`) autoriza una
promoción. No uses `--lab-mode` para una promoción real.

Salida esperada: `"verdict": "PROMOTE"` (exit 0) con
`"labMode": false`. En kind el veredicto trae dos `NOT_RUN`
honestos, no fallos: `networkpolicy-enforcement-not-evidenced`
(sin evidencia de sonda con esquema ligado no hay PASS, ni
siquiera con un CNI de nombre conocido) y
`csi-driver-not-run` (local-path no es CSI). Con `--strict` esos
`NOT_RUN` deniegan: en un clúster real, promueve solo con tráfico
real denegado evidenciado, CNI que aplique la política y driver
CSI presente.

Qué cierra HDB-337 (antes atajos declarados, ahora denegaciones):

- **Flags esperados ausentes deniegan** en modo normal (imagen y
  chart); solo `--lab-mode` explícito los omite, registrado en el
  veredicto y denegado con `--strict`.
- **El digest de chart observado lo deriva el gate del registro**
  (`--chart-manifest-url`); el valor del llamante solo vale en
  `--lab-mode`.
- **El Deployment vivo se cruza con el renderizado**: imagen por
  digest exacta, réplicas (render 1; vivo distinto deniega,
  p. ej. 2 réplicas vivas), volúmenes (origen y nombre referenciado:
  claim, Secret o fuentes proyectadas), `serviceAccountName` y,
  por contenedor/init/ephemeral, `securityContext` privilegiado
  (`privileged`, uid, escalación, capabilities), `env`/`envFrom`
  (valores y referencias) e `imagePullSecrets` del pod. Una
  deriva viva con render limpio (p. ej. `privileged: true` o un
  `envFrom.secretRef` solo en vivo) deniega
  (`deployment-live-*-mismatch`). Sin Deployment vivo en el
  snapshot, deniega (`deployment-live-missing`).
- **El selector de la NetworkPolicy renderizada se verifica**
  contra las etiquetas de los pods, y la política **viva se cruza
  con la renderizada** (mismo nombre y mismo `podSelector`,
  `policyTypes`, `ingress` y `egress`): una política renombrada o
  editada que aún seleccione los pods deniega
  (`networkpolicy-live-differs-from-rendered`).
- **Subjects `Group`/`User` evaluados**: un binding de grupo o
  usuario a un rol privilegiado (`cluster-admin`, comodín o
  lectura de Secretos) deniega igual que a la ServiceAccount de la
  app (`system:masters` → `cluster-admin` incluido). Un binding a
  un rol estrecho no deniega. Excepción acotada por **tuplas
  exactas**: solo se exime un binding vivo si es
  `ClusterRoleBinding` Y su nombre está en el conjunto de
  plataforma **Y** su `roleRef` es exactamente el de plataforma
  para ese nombre **Y** sus subjects son exactamente los de
  plataforma (sin extras). Cualquier desviación deniega: un
  subject extra, un `RoleBinding` homónimo, otro `roleRef` u otro
  nombre. El nombre solo **no** exime nada — los nombres se
  repiten entre kinds/namespaces y subjects/`roleRef` se pueden
  añadir a un binding existente (dictamen goldfish, con sondas:
  `cluster-admin` con Group `attackers`, RoleBinding homónimo y
  `system:monitoring`→`cluster-admin` con User atacante deniegan).
- **`envFrom.secretRef`, `hostNetwork`/`hostPID`/`hostIPC` e
  `initContainers`/`ephemeralContainers` privilegiados deniegan**
  (también en el Deployment vivo para los flags de host).
- **Services recogidos y NodePort denegado sin excepción**: el
  snapshot recoge los Services del namespace; un Service
  `NodePort` (o con `nodePort`) renderizado o vivo deniega siempre
  (`service-nodeport-exposed`). No existe justificación por
  anotación: la anotación la escribe el mismo render que expone
  el servicio (auto-atestación del auditado; un `reason` de
  cualquier longitud sería relleno, no evidencia). El perfil
  privado es ClusterIP-only. Un snapshot sin colección `services`
  deniega (`service-snapshot-missing`).
- **Enforcement sin PASS por nombre y sin evidencia fabricable
  trivial**: el PASS por nombre de CNI o DaemonSet se eliminó. El
  chequeo `networkpolicy-enforcement` solo pasa con evidencia de
  **tráfico real denegado** con **esquema ligado obligatorio**
  (`--networkpolicy-enforcement-evidence` o el campo equivalente
  del snapshot): `result`, `namespace` (debe igualar el del gate),
  `context`/`cluster`, `target` (IP y/o pod), `port`, `source.pod`
  con `outsideSelector: true`, `attempts`,
  `timeoutSecondsPerAttempt`, `startedAt` y `finishedAt` ISO-8601.
  Un `{"result": "denied"}` pelado o cualquier campo ausente
  **deniega** (`networkpolicy-enforcement-evidence-malformed`,
  con los motivos nombrados en el veredicto); un resultado
  `allowed` observado es **FAIL siempre**, también sin
  `--strict` (`networkpolicy-enforcement-allowed`): si el tráfico
  que la política debe denegar llegó, el CNI no aplica aquí. Sin
  evidencia alguna queda `NOT_RUN` y `--strict` deniega. **Límite
  de confianza declarado**: el fichero de evidencia es una
  atestación del operador que el gate no puede verificar
  criptográficamente; el esquema ligado la hace concreta y
  auditable contra el clúster, no auténtica (mismo límite que la
  evidencia de HDB-303). La
  sonda ejercitada en vivo (HDB-337: 30 intentos desde un pod
  fuera del selector contra un listener seleccionado por la
  política) fue **denegada** en ese clúster kind, y con esa
  evidencia el gate dio PASS de enforcement; sin pasar la
  evidencia, el mismo gate deja el chequeo en `NOT_RUN` (ver
  [`compat/evidence/hdb-337/`](../../compat/evidence/hdb-337/)).

Huecos restantes (declarados, no escondidos; lo que el gate **no**
prueba):

- **Deriva fuera de los campos cruzados**: el cruce vivo↔render
  compara imagen, réplicas, volúmenes (origen + referencia, no
  `mountPath`/`readOnly`/`subPath`), ServiceAccount, flags de
  host, `securityContext` de pod (uid/gid, non-root, fsGroup,
  seccomp) y por contenedor (privilegio, capabilities, seccomp),
  `env`/`envFrom` (valores y referencias) e `imagePullSecrets`,
  más RBAC, NetworkPolicy y NodePort. **No** compara `args`,
  recursos, sondas, `command`, etiquetas/anotaciones más allá del
  selector, ni la imagen (`image`) de init/ephemeral contra
  ningún digest esperado (solo su postura, su env y sus Secretos).
- **Bindings fuera del snapshot**: solo se escanean los bindings
  renderizados y los del namespace (más todos los
  `ClusterRoleBinding`). Un `RoleBinding` de otro namespace no se
  ve. Grupo/usuario a rol **estrecho** pasa por diseño.
- **Services que no son NodePort**: un Service `LoadBalancer`
  renderizado sin `nodePort` explícito o un Service `ClusterIP`
  extra no deniegan; en vivo el `nodePort` asignado por el
  proveedor sí dispararía el chequeo.
- **`envFrom.configMapRef`** no se chequea (no es un Secreto);
  `secretRef`/`secretKeyRef`/montajes se comparan por **nombre**
  contra la lista permitida, sin leer valores.
- **Digest de chart: confianza en la URL del registro**. La
  derivación verifica el **cuerpo** del manifiesto (GET obligatorio:
  SHA-256 de los bytes; cabecera y cuerpo deben coincidir; un 405
  o un cuerpo vacío deniega como error de entrada, sin fallback a
  cabecera). El límite residual es la propia URL: quien controle
  el registro puede servir cualquier manifiesto, pero su digest
  quedará registrado y deberá coincidir con el pin esperado.
  La lectura va sin credenciales; un registro privado que exija
  auth devuelve error de entrada (deniega, exit 2). Provisionar
  esa lectura autenticada queda fuera.
- **Pods y ephemera posteriores**: el gate evalúa manifiestos y
  snapshot; no prueba que el pod esté Ready ni detecta un
  `ephemeralContainers` añadido después vía subresource que el
  snapshot de Deployments no refleje.

Denegaciones (`"verdict": "DENY"`, exit 1) y su código:

| Caso | Código |
| --- | --- |
| Digest de imagen distinto del esperado | `digest-mismatch` |
| Imagen por etiqueta (`:latest`, `:<tag>@digest`) | `image-not-pinned-by-digest` |
| Flag esperado ausente en modo normal | `expected-image-repository-missing`, `expected-image-digest-missing`, `expected-chart-digest-missing` |
| Digest de chart no derivado del registro | `chart-digest-not-derived` |
| Digest del chart OCI distinto | `chart-digest-mismatch` |
| `cluster-admin` ligado a la ServiceAccount de la app | `broad-credentials-cluster-admin` |
| Bindings cluster-wide, comodines RBAC o lectura de Secretos | `broad-credentials-*` |
| Grupo/usuario ligado a rol privilegiado (fuera de tupla bootstrap exacta) | `broad-credentials-group-binding`, `broad-credentials-user-binding` |
| Token de ServiceAccount automontado | `sa-token-automount-not-disabled` |
| Contenedor/init/ephemeral privilegiado o uid 0 | `privileged-container`, `privilege-escalation-allowed` |
| `hostNetwork`/`hostPID`/`hostIPC` | `host-namespaces-shared` |
| Secret renderizado o montaje de Secret inesperado | `rendered-secret-present`, `unexpected-secret-mount`, `unexpected-secret-envfrom` |
| Deployment vivo distinto del render (réplicas, imagen, volúmenes, SA, securityContext, env, imagePullSecrets) | `deployment-live-*-mismatch`, `deployment-live-missing` |
| Service NodePort (sin excepción posible) | `service-nodeport-exposed`, `service-snapshot-missing` |
| Sonda de enforcement permitida (tráfico llegó) | `networkpolicy-enforcement-allowed` |
| Evidencia de enforcement malformada o incompleta | `networkpolicy-enforcement-evidence-malformed` |
| Sin NetworkPolicy en el namespace | `networkpolicy-missing` |
| NetworkPolicy que no selecciona los pods | `networkpolicy-selector-mismatch`, `networkpolicy-rendered-selector-mismatch` |
| NetworkPolicy viva distinta de la renderizada | `networkpolicy-live-differs-from-rendered` |
| Ingress/egress abiertos en la política | `networkpolicy-ingress-open`, `networkpolicy-egress-open` |
| Sin evidencia de almacenamiento/CSI | `csi-evidence-missing` |
| Provisioner o PVC de la evidencia no coinciden con el clúster | `csi-evidence-provisioner-mismatch`, `csi-evidence-pvc-mismatch` |

Tests offline de cada código (82 casos):
`python3 deploy/promotion/test_check_promotion.py`.

## Paso 8 — Ejemplo Flux fijado

```sh
python3 deploy/promotion/check_promotion.py render-flux \
  --template deploy/promotion/flux/helmrelease.yaml \
  --output /tmp/hodei-boards-flux.yaml \
  --namespace "$NS" \
  --chart-url "oci://$REGISTRY/charts" \
  --chart-version "$CHART_VERSION" \
  --chart-digest "$CHART_DIGEST_OBSERVED" \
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
El endurecimiento HDB-337 (flags obligatorios, cruces en vivo,
NodePort, Group/User, enforcement por tráfico real) ejercita en
vivo el camino feliz en modo normal sin `--lab-mode` y los tres
negativos de HDB-305 en
[`compat/evidence/hdb-337/`](../../compat/evidence/hdb-337/).
