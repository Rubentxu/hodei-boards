# Operación de Hodei Boards alojado (OPS-01, perfil parcial)

Esta guía describe la instalación, el respaldo y la recuperación de una
instancia de equipo de Hodei Boards desde su imagen OCI y su chart de
Helm. Es un **perfil parcial instalable**: instala y opera el servicio
con capacidades declaradas, sin afirmar paridad completa con
Backlog.md. La certificación de paridad completa corresponde a PAR-20
(HDB-28) y no se hereda aquí; el manifiesto
[`deploy/install-manifest.json`](../install-manifest.json) lo declara.

## Imagen OCI

Hay **una sola definición de imagen**:
[`deploy/oci/Dockerfile`](Dockerfile) (HDB-285). Se construye igual
con Podman y con Docker —misma sintaxis portable, sin reconstruir el
binario— desde el binario release del carril build-once (HDB-279)
preparado en un directorio de contexto con el entrypoint y los textos
legales del producto:

```sh
python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)"
stage=$(mktemp -d)
cp "$(cargo metadata --locked --offline --format-version 1 --no-deps | jq -r .target_directory)/x86_64-unknown-linux-gnu/release/hodei-boards" "$stage/hodei-boards"
cp deploy/oci/entrypoint.sh LICENSE "$stage/"
cp crates/hodei-boards/assets/web/NOTICE.md "$stage/NOTICE-web.md"
cp crates/hodei-boards/assets/web/Geist-OFL.txt "$stage/"
podman build -f deploy/oci/Dockerfile -t hodei-boards:0.1.0 "$stage"
docker build -f deploy/oci/Dockerfile -t hodei-boards:0.1.0 "$stage"   # la misma imagen
```

La comprobación completa (construcción y sondas) es ejecutable:

```sh
python3 scripts/oci_image_check.py --binary <binario-build-once> --runner podman
```

La imagen lleva metadatos OCI (título, versión y revisión ligadas al
`--version` del propio binario, licencia MIT), ejecuta como uid/gid
10001 (`boards`), declara `STOPSIGNAL SIGTERM` y no contiene Git,
Python, Podman, Docker, Cargo ni Rust: dentro solo hay el sistema
base Debian, `busybox-static` y `ca-certificates` fijados por versión,
con la base fijada por digest (véase
[`OS-LICENSES.md`](OS-LICENSES.md) para las licencias del sistema
operativo: referencias y procedencia, con los textos en
`/usr/share/doc/<paquete>/copyright` dentro de la propia imagen).

El proceso principal es el binario: el entrypoint
([`entrypoint.sh`](entrypoint.sh)) termina en `exec`, así que el
servidor es el PID 1 y recibe `SIGTERM` directamente, sin init
intermedio. El arranque es explícito: sobre un volumen vacío solo
inicializa un proyecto cuando el operador pide el primer arranque con
`HODEI_BOARDS_BOOTSTRAP=1`; sin esa petición se niega a arrancar, y
ante un estado parcial (datos sin `backlog/config.yml`) falla sin
escribir. Un fallo de inicialización aborta el arranque a la vista:
nada de init silencioso. Si el volumen ya contiene un proyecto, se
sirve tal cual. La sonda de salud de la imagen (`HEALTHCHECK`) usa
`busybox wget` contra `/healthz`. El directorio de datos (`/var/lib/hodei-boards`)
contiene la raíz del proyecto: el árbol `backlog/` (fuente canónica)
y `.hodei-boards/` (estado operacional). El cliente web va embebido
en el binario; no hay ficheros de assets separados que instalar. Al
arrancar no se requieren Artifacts, Factory ni grafo: el servicio
local funciona sin ellos y lo declara en `GET /api/capabilities`.

Con la raíz de solo lectura, lo único escribible es el volumen de
datos y un tmpfs en `/tmp` (donde la imagen apunta su caché):

```sh
podman run --rm -p 127.0.0.1:6420:6420 \
  --read-only --tmpfs /tmp \
  -e HODEI_BOARDS_BOOTSTRAP=1 \
  -v boards-data:/var/lib/hodei-boards \
  hodei-boards:0.1.0
curl -fsS http://127.0.0.1:6420/readyz
curl -fsS http://127.0.0.1:6420/api/capabilities
```

Tras el primer arranque, los siguientes se hacen sin
`HODEI_BOARDS_BOOTSTRAP` sobre el mismo volumen.

Ningún secreto va dentro de la imagen: la credencial, cuando exista,
llega por volumen, por el entorno inyectado desde un Secret de
Kubernetes (SecretRef) o por el contrato externo de Hodei Authz. El
binario no lee credenciales de su imagen ni de estos documentos.

## Chart de Helm

El chart vive en [`deploy/helm/hodei-boards/`](../helm/hodei-boards/)
y define **dos perfiles** (`profile`): el **privado** (HDB-280), un
escritor, imagen fijada por digest, volumen retenido y acceso por
túnel; y el **de equipo autorizado** (HDB-293,
[`values-team.yaml`](../helm/hodei-boards/values-team.yaml)), que
despliega el proceso `serve-team` sobre TLS. Su
[`values.schema.json`](../helm/hodei-boards/values.schema.json)
junto con las guardas de perfil de `templates/_helpers.tpl` rechazan
toda combinación que un perfil no puede servir (segunda réplica,
capacidades que no corresponden al proceso, `LoadBalancer`,
políticas desactivadas, etiquetas de imagen o valores secretos), así
que por valores no puede describir un despliegue que el binario no
sirve. No contiene credenciales: en el perfil privado
`authz.existingSecret` queda vacío y ningún secreto se monta; en el
de equipo solo se referencia por nombre el Secret del operador
(`team.existingSecret`). Hodei Authz (`hodei-authz =0.1.2`,
`hodei-authz-axum =0.2.1`) sigue siendo **contrato externo
documentado**. La red queda denegada por defecto
(`NetworkPolicy` sin reglas en el perfil privado) y el operador
entra por `kubectl port-forward`. Los recursos van por valores
(`requests`/`limits`). El perfil privado se describe en el resto de
esta sección; el de equipo, en
[Servidor de equipo en Kubernetes](#servidor-de-equipo-en-kubernetes-hdb-293).

El modelo es de **un solo escritor**: el chart rechaza
`replicaCount != 1`, porque la alta disponibilidad sin exclusión de
escritores demostrada no está soportada, y fija la estrategia
`Recreate`. Sin operador/CRD y sin base de datos global: la
persistencia es propia de esta instancia (PVC `ReadWriteOncePod` en
`/var/lib/hodei-boards`, anotado `helm.sh/resource-policy: keep` para
conservarse tras `helm uninstall`).

Arranque compartido: el script de arranque del contenedor vive en el
helper `hodei-boards.startupScript` del chart, y el entrypoint de la
imagen OCI ([`entrypoint.sh`](entrypoint.sh)) implementa la misma
semántica para que chart e imagen no deriven: en un volumen vacío
solo inicializa un proyecto cuando el arranque está pedido
explícitamente (`bootstrap=true` en el chart,
`HODEI_BOARDS_BOOTSTRAP=1` en la imagen); con datos parciales falla
sin escribir; sin proyecto y sin esa petición se niega a arrancar.
Los tests de `scripts/test_oci_image.py` fijan esa semántica.

Instalación en un clúster (paso del operador; sin clúster real la
evidencia es local: `python3 deploy/helm/validate_chart.py` ejerce
`helm lint --strict`, el render de las tres configuraciones y la
validación estricta de esquemas, y el install queda `NOT_RUN`):

```sh
REPOSITORY='<registro>/<ruta>'          # sin etiqueta ni esquema
DIGEST='sha256:<64 hex del manifiesto>' # digest verificado de la imagen
python3 deploy/helm/validate_chart.py
helm lint deploy/helm/hodei-boards --strict \
  --set image.repository="$REPOSITORY" --set-string image.digest="$DIGEST" \
  --set bootstrap=true
# kind, por ejemplo:
kind create cluster --name hodei-boards
podman load -i hodei-boards_0.1.0.tar   # imagen construida arriba
helm install hodei-boards deploy/helm/hodei-boards --namespace hodei-boards --create-namespace \
  --set image.repository="$REPOSITORY" --set-string image.digest="$DIGEST" --set bootstrap=true
kubectl -n hodei-boards get pods,svc,networkpolicy
kubectl -n hodei-boards port-forward svc/hodei-boards 6420:6420
curl -fsS http://127.0.0.1:6420/readyz
```

`bootstrap=true` se reserva a la instalación nueva sobre un volumen
vacío: tras el primer arranque se instala con `bootstrap=false`. Para
un volumen restaurado se adjunta el claim existente con
`--set persistence.existingClaim=<claim>` en todas las operaciones y
se omite `bootstrap=true`, comprobando antes clase, modo y tamaño del
claim.

## Servidor de equipo en Kubernetes (HDB-293)

El perfil de equipo despliega el proceso **`serve-team`** (HDB-281)
—la API alojada y el navegador **con puerta de autorización** sobre
un único listener TLS—, nunca el `browser` local monousuario. El
contenedor conserva el entrypoint de la imagen OCI unificada
(HDB-285: UID 10001, raíz de solo lectura, `STOPSIGNAL`, `exec` como
PID 1): no hay `command` que lo sustituya, solo `args` con
`serve-team`, y el entrypoint se niega a arrancar sin proyecto en el
volumen (no hay bootstrap en este perfil: el operador restaura el
checkout en el volumen antes de instalar). El despliegue fija
`HODEI_BOARDS_HOSTED_MODE=1`, con lo que
el propio binario rechaza el comando `browser` local y `serve-team`
sigue exento (despacho HDB-27/HDB-281): la incompatibilidad con el
navegador local la hace cumplir el proceso, no solo el chart.

### Inicializador compartido (HDB-423)

`serve-team` incorpora el plan y la ejecución que comparten todos los
instaladores (servicio de usuario, Compose, Helm y OCI) sobre un
volumen gestionado vacío y sin Git:

```sh
# Plan: valida configuración, referencias de secretos y TLS sin escribir nada.
hodei-boards serve-team --plan --data-dir /var/lib/hodei-boards \
  --account <cuenta> --workspace <espacio> --project-id <proyecto> \
  --source <fuente> --initial-secret-file <fichero> \
  --admin-secret-file <fichero> --tls-cert <pem> --tls-key <pem> --json
# Ejecución: aprovisiona almacén gestionado, política mínima e identidad inicial.
hodei-boards serve-team --init --data-dir /var/lib/hodei-boards \
  --account <cuenta> --workspace <espacio> --project-id <proyecto> \
  --source <fuente> --initial-secret-file <fichero> \
  --admin-secret-file <fichero> --tls-cert <pem> --tls-key <pem>
```

El almacén gestionado queda bajo `<data-dir>`: `backlog/` es el primer
proyecto sin Git y `.hodei-boards/` guarda `init-state.json` (máquina de
estados reanudable), `registry.json` (un espacio, una fuente y un
proyecto), `policy.cedar` (denegación por defecto; solo la identidad
inicial recibe las acciones declaradas de Boards), `identities.tsv`
(solo digests durables; la identidad inicial de un uso nunca se guarda
ahí como credencial durable) e `initial-identity.json` (caducidad y
consumo del secreto inicial). Los secretos inicial y de administración
se leen como referencias externas a ficheros y nunca se imprimen ni se
guardan en claro. Interrumpir la ejecución entre pasos y reanudarla no
reemite credenciales ni reinicia el consumo; un corte dentro del paso
de almacén con `init-state.json` propio se reanuda si `backlog/` solo
contiene directorios vacíos creados por el inicializador o si el corpus
es válido y falta `registry.json`; cualquier contenido ajeno o
corrupto exige recuperación explícita. Repetir `--init` tampoco reabre
el acceso. Un estado desconocido o un volumen parcial ajeno (contenido
previo sin estado gestionado, ficheros extraños o un secreto externo
distinto) se rechaza con recuperación explícita. El servidor consulta
la identidad inicial de un uso antes que las identidades durables en
cualquier modo que detecte estado gestionado (`--data-dir` o banderas
explícitas sobre el volumen, sin `--data-dir`), de modo que consumido o
vencido no permite volver a entrar (401) por ninguna superficie ni modo
de servicio; las credenciales durables siguen funcionando. Un
`--policy-revision` explícito distinto del estado gestionado se rechaza
como conflicto en vez de ganar en silencio.

Límites declarados de este corte: el inicializador valida el material
TLS como prerrequisito pero no lo copia al estado gestionado; el
servidor se arranca con `serve-team --data-dir <data-dir>` más las
referencias `--tls-cert`/`--tls-key`, y deriva el resto del estado
gestionado. El perfil Helm todavía no invoca el inicializador (lo hará
HDB-428) y este corte sirve el perfil de un solo proyecto (varios
espacios y proyectos en el mismo proceso es HDB-424). El secreto inicial
de un uso no se canjea aquí por una credencial durable: las invitaciones
de colaboradores son HDB-430.

Topología declarada, sin fingir de más: **una sola réplica**
(`replicaCount: 1` y estrategia `Recreate`, como en el perfil
privado), porque el registro de fuentes y proyectos de `serve-team`
es **en memoria** y se siembra desde la configuración al arrancar
(HDB-281); el corpus Markdown y el store local viven en el volumen
de datos (`/var/lib/hodei-boards`, `ReadWriteOncePod`, retenido con
`helm.sh/resource-policy: keep`). La capa PostgreSQL externa
(HDB-286: migrador y runtime separados, TLS verificado) queda
**declarada y aún no cableada** en este proceso: el perfil la
declara en `postgres:` con `enabled` fijado a `false` (activarla
falla el render), las capacidades declaran
`hostedPostgresServer: false` y el egress queda cerrado; cablearla
es composición posterior y abrirá egress solo a
`postgres.host:postgres.port`. Nota de honestidad:
`GET /api/capabilities` responde hoy el perfil `local` (handler del
router local que `serve-team` compone tal cual, HDB-281); la
declaración de este despliegue es el ConfigMap
`capabilities.json` (`hostedHttpServer: true`), que describe el
proceso compuesto y no ese endpoint heredado, pendiente de
alineación en el binario. El listener público es TLS en el
puerto 6420 (`--host 0.0.0.0` dentro del pod) y el de administración
queda en loopback del pod (`127.0.0.1:6421`, exigido por el propio
`serve-team`): no tiene puerto en el Service, así que ni
`/admin/healthz` ni `/admin/diagnostics` salen del pod. Las sondas
del chart son `httpsGet` sobre `/readyz` y `/healthz` en el listener
TLS; las métricas Prometheus (`GET /metrics` del listener público)
se comprueban desde dentro del clúster, por ejemplo:

```sh
kubectl -n <ns> port-forward svc/<release> 6420:6420
curl -kfsS https://127.0.0.1:6420/metrics
curl -kfsS https://127.0.0.1:6420/readyz
# Administración solo dentro del pod (sin Service):
kubectl -n <ns> exec deploy/<release> -- \
  wget -q -O - http://127.0.0.1:6421/admin/healthz
```

### Credenciales: un Secret existente, cero valores en el release

Toda credencial llega en **un Secret creado por el operador**,
referenciado solo por nombre (`team.existingSecret`, obligatorio:
sin él el render falla con el motivo). Claves exactas:

| Clave | Contenido | Pieza que lo consume |
| --- | --- | --- |
| `identities` | Fichero TSV `subject<TAB>account<TAB>user\|admin<TAB>sha256(token)` | `--identities` (HDB-281) |
| `tls.crt` | Cadena PEM del certificado TLS | `--tls-cert` |
| `tls.key` | Clave privada PEM | `--tls-key` |
| `policy.cedar` | Bundle Cedar publicado al arrancar | `--policy` |

```sh
kubectl -n <ns> create secret generic hodei-boards-equipo \
  --from-file=identities=<fichero-identidades> \
  --from-file=tls.crt=<cadena-pem> \
  --from-file=tls.key=<clave-pem> \
  --from-file=policy.cedar=<bundle.cedar>
```

El chart monta ese Secret en solo lectura
(`/run/secrets/hodei-boards`, `defaultMode 0400`, `optional: false`:
sin Secret el pod no arranca) y **no renderiza ningún Secret ni
acepta valores sensibles**: claves desconocidas (`team.password`),
revisiones con forma PEM o marcadores PEM en valores o en el render
los rechazan el esquema y el escaneo del validador. La **rotación**
es sustituir el contenido de ese Secret y reiniciar, sin tocar el
release:

```sh
kubectl -n <ns> create secret generic hodei-boards-equipo \
  --from-file=identities=<nuevas-identidades> \
  --from-file=tls.crt=<nueva-cadena> \
  --from-file=tls.key=<nueva-clave> \
  --from-file=policy.cedar=<nuevo-bundle> \
  --dry-run=client -o yaml | kubectl apply -f -
kubectl -n <ns> rollout restart deployment/<release>
kubectl -n <ns> rollout status deployment/<release>
```

(El render es insensible a la rotación a propósito: solo cambia la
referencia por nombre; la prueba de render es que el manifiesto
contiene únicamente `secretName` y rutas a ficheros.)

### Entrada: sin Ingress por defecto, Gateway API opcional

El chart **no tiene plantilla de Ingress**: por construcción nunca
renderiza uno. La entrada por defecto es el Service `ClusterIP`
6420 dentro del clúster (y las `NetworkPolicy` mínima: entrada
denegada hasta que el operador escriba la regla exacta, egress
cerrado). La entrada externa opcional es **Gateway API**, desactivada
por defecto (`gateway.enabled: false`), con paso de TLS
(`Passthrough` + `TLSRoute`): `serve-team` termina el TLS él mismo
con su certificado del Secret, extremo a extremo, y el Gateway solo
enruta por SNI. Activarla exige `gateway.className` y
`gateway.hostname` expresos (sin ellos el render falla) y CRDs de
Gateway API con el canal experimental para `TLSRoute`
(`gateway.networking.k8s.io/v1alpha2`); además hay que añadir a
`networkPolicy.ingress` la regla exacta desde el namespace del
Gateway. Con `gateway.enabled` el validador comprueba la estructura
(Gateway `TLS`/`Passthrough` en 443 y `TLSRoute` al puerto 6420);
los esquemas estrictos de núcleo no cubren CRDs de Gateway API, así
que esa parte queda estructural y declarada como tal, no como validación
de esquema.

### Instalación y evidencia (sin clúster real: NOT_RUN en vivo)

```sh
REPOSITORY='<registro>/<ruta>'          # sin etiqueta ni esquema
DIGEST='sha256:<64 hex del manifiesto>' # digest verificado de la imagen
python3 deploy/helm/validate_chart.py   # ambos perfiles, sin clúster
helm template boards deploy/helm/hodei-boards --namespace boards \
  -f deploy/helm/hodei-boards/values-team.yaml \
  --set image.repository="$REPOSITORY" --set-string image.digest="$DIGEST" \
  --set team.existingSecret=hodei-boards-equipo \
  --set team.account='<cuenta>' --set team.source='<fuente>' \
  --set team.projectId='<segmento>' --set team.publicHost='<host-publico>'
helm install boards deploy/helm/hodei-boards --namespace <ns> \
  -f deploy/helm/hodei-boards/values-team.yaml \
  --set image.repository="$REPOSITORY" --set-string image.digest="$DIGEST" \
  --set team.existingSecret=hodei-boards-equipo \
  --set team.account='<cuenta>' --set team.source='<fuente>' \
  --set team.projectId='<segmento>' --set team.publicHost='<host-publico>'
```

La evidencia reproducible vigente es `python3 deploy/helm/validate_chart.py`
(helm + kubeconform; en la entrega HDB-293: 195 checks, 0 fallos):
lint estricto y render de los tres casos privados y de los tres de
equipo (base, PVC existente, Gateway), validación estricta de
esquemas de los objetos de núcleo (1.32/1.34/1.36), escaneo de
valores sensibles en fuentes y renders, y los rechazos de ambos
perfiles (entre otros: segunda réplica, `bootstrap` en equipo,
perfil `browser`, capacidades sin puerta, secreto ausente, Gateway
sin clase/host o fuera del perfil de equipo, PostgreSQL cableado
en falso, egress abierto y secreto embebido). **Sin clúster real en
esta máquina** (hay binario `kind` pero ningún clúster creado), la
instalación en vivo queda **`NOT_RUN`** y se declara así: la prueba
es de render y validación. Reversión: `helm uninstall` conserva el
PVC (`helm.sh/resource-policy: keep`) y el Secret del operador no lo
toca el chart, así que volver es reinstalar con el mismo Secret y
volumen.

## Salud, readiness, métricas y apagado

| Señal | Semántica |
| --- | --- |
| `GET /healthz` | Liveness: el proceso sirve. Nunca afirma recuperación. |
| `GET /readyz` | Readiness: `200` solo con proyecto inicializado y store operacional abrible; `503 {"ready":false,"store":"unavailable"}` ante corrupción o ausencia. Es la sonda `readinessProbe` del chart. |
| `GET /metrics` | Exposición Prometheus: `hodei_boards_up`, `hodei_boards_ready`, `hodei_boards_initialized`, `hodei_boards_uptime_seconds`, `hodei_boards_version_info{version,revision,profile}`. Sin secretos y sin etiquetas de alta cardinalidad. |
| `GET /api/capabilities` | Versión, revisión, perfil y capacidades declaradas por el proceso que responde (no por el chart). |

Ante `SIGTERM`/`SIGINT` el servidor drena las peticiones en curso
(apagado ordenado) antes de salir. Tras un reinicio, las consultas
deben mostrar la misma revisión de las tareas; la caché de lectura es
reconstruible (borrar `HODEI_BOARDS_CACHE_DIR` fuerza reindexación y
no cambia las respuestas).

## Qué se respalda (y qué no)

| Contenido | Respaldo | Nota |
| --- | --- | --- |
| `backlog/` (config, tareas, documentos, decisiones, borradores, hitos) | Sí | Fuente canónica (autoridad de contenido). |
| `backlog/.evidence/` | Sí | Evidencia AG-03 y aceptaciones persistidas. |
| `backlog/.locks/` (registros de claim) | Sí | Claims AG-01 de fichero; los mutex transitorios `*.mutex` no. |
| `backlog/.proposals/` | Sí | Propuestas AG-04. |
| `.hodei-boards/operational-state/execution.db` | Sí | Journal HST-02 (operaciones, leases, cabezas), solicitudes/recibos INT-01, outbox de auditoría, proyecciones. Copia consistente vía API de respaldo de SQLite. |
| Caché de lectura de tareas | No | Reconstruible por reindexación; fuera del respaldo imprescindible. |
| PostgreSQL (perfil alojado, feature `hosted-postgres`) | `pg_dump` | Mismas ocho tablas del contrato `OperationStore` (incluida `schema_migrations`); ver abajo y ../postgres/README.md. |

## Respaldo y restauración (perfil local)

```sh
# Con el servicio en marcha o parado; la copia de SQLite es consistente.
packaging/backup.sh /var/lib/hodei-boards /tmp/hodei-boards-backup.tar.gz
# El destino debe estar vacío; verifica SHA-256 e integridad SQLite
# ANTES de instalar nada.
packaging/restore.sh /tmp/hodei-boards-backup.tar.gz /var/lib/hodei-boards-restored
```

El respaldo no cifra: proteja el destino como cualquier copia de
datos y no coloque credenciales dentro del árbol del proyecto.

## Restauración: reconciliación obligatoria antes de escritores

Restaurar ficheros no basta: hay que reconciliar el estado antes de
aceptar escritores, en este orden:

1. **Readiness primero.** Al arrancar sobre lo restaurado, `/readyz`
   no afirma listo hasta recuperar la autoridad (proyecto + store).
   Si el store restaurado está corrupto, `/healthz` sigue `200` y
   `/readyz` responde `503`: es el estado intermedio honesto, no un
   listo falso.
2. **Operaciones pendientes del journal.** Una operación en
   `Prepared`/`Indeterminate` (prepare sin confirm) sobrevive a la
   restauración con su fuente/ref. Un escritor nuevo es rechazado
   (`UnresolvedEffects`) mientras exista; se reconcilia contra la
   fuente observada (`Present` confirma en el commit/ref observados;
   `Absent` la marca fallida) y solo entonces el sucesor adquiere el
   lease con la siguiente generación, cercenando (`fencing`) al
   escritor anterior. La prueba `ops_recovery` lo ejercita extremo a
   extremo sobre el fichero restaurado.
3. **Claims.** Los registros restaurados se conservan tal cual: un
   claim con lease expirado sigue expirado (no resucita) y
   `task explain` lo muestra; otro actor puede reclamar. Un claim
   vigente se conserva y sigue reteniendo. Nunca se acepta un
   escritor nuevo saltándose esta reconciliación.
4. **Solicitudes y recibos (INT-01).** Los recibos operacionales se
   restauran con el journal; reindexar o reconstruir proyecciones no
   repite ejecuciones (la deduplicación por identidad del outbox
   queda intacta) ni pierde recibos confirmados: re-entregar tras la
   restauración reproduce duplicados sin quemar intentos nuevos.
5. **Proyecciones e índices** se reconstruyen desde las revisiones
   confirmadas del journal (`rebuild_projection`); no forman parte
   del respaldo imprescindible.

## Respaldo PostgreSQL (perfil alojado)

Con la feature `hosted-postgres`, el mismo contrato vive en ocho
tablas (las siete del journal más `schema_migrations`, HDB-286). Respaldo y restauración reales (ejercitados por la evidencia
HDB-36 contra una instancia temporal):

```sh
pg_dump "$DATABASE_URL" \
  -t operations -t writer_leases -t confirmed_heads \
  -t operational_receipts -t projection_heads -t projection_entries \
  -t audit_outbox -t schema_migrations -Fc -f hodei-boards.dump
createdb hodei-boards-restored
pg_restore --dbname=dbname=hodei-boards-restored --clean --if-exists hodei-boards.dump
```

Después de restaurar, aplica la misma reconciliación: operaciones
pendientes antes que escritores nuevos, claims expirados sin
resucitar, recibos confirmados intactos.

## Publicación (no ejecutada)

La publicación en un registry o marketplace requiere un destino
autorizado expresamente; a fecha de esta guía no lo hay, así que el
paso queda **documentado y `NOT_RUN`** en la evidencia:

```sh
# Requiere destino autorizado (registry del equipo):
podman tag hodei-boards:0.1.0 <registry-autorizado>/hodei-boards:0.1.0
podman push <registry-autorizado>/hodei-boards:0.1.0
helm package deploy/helm/hodei-boards --destination /tmp/charts
helm push /tmp/charts/hodei-boards-0.1.0.tgz oci://<registry-autorizado>/charts
```

## Multi-arquitectura (HDB-303)

La definición de imagen es única (`Dockerfile`); lo que cambia por
arquitectura es la base fijada por digest y el binario, nunca al
revés. El manifiesto preparado por arquitectura vive en
[`multiarch.json`](multiarch.json): `linux/amd64` está soportada
con la base fijada actual (HDB-285), y `linux/arm64` queda
**experimental** con su digest base upstream
(`debian:trixie-slim` sí publica `linux/arm64`, verificado en el
índice) pero **sin imagen construida**: en el host de evidencia
(x86_64) no hay binario aarch64 viable (sin sysroot glibc para el
cruce) ni runner nativo arm64, y QEMU no cuenta como nativo. En un
runner nativo arm64: `build_once.py --target
aarch64-unknown-linux-gnu`, mismo contexto con ese binario, y
`podman build --platform linux/arm64` con la base arm64 de
`multiarch.json`; después, índice OCI con ambos descriptores y
prueba por arquitectura antes de anunciar nada (la política de
plataformas y la guarda de canal están en
[`packaging/platforms.json`](../../packaging/platforms.json)).

## PipelineK

El pipeline local ([`pipeline.kts`](../../pipeline.kts)) incluye las
etapas `ops-chart` —que ejecuta
`python3 deploy/helm/validate_chart.py`: lint estricto, los renders
de los perfiles privado (HDB-280) y de equipo (HDB-293) con
validación estricta de esquemas de núcleo, escaneo de valores
sensibles y el rechazo de las variantes inválidas de ambos
perfiles— y `ops-image` (construcción
de la imagen OCI única desde el binario build-once con sus sondas de
metadata, bootstrap explícito, estado parcial, raíz solo lectura y
SIGTERM, vía `scripts/oci_image_check.py`), además de las suites del
workspace.
La evidencia
reproducible es `compat/runner/hdb36_receipt.py` →
`compat/evidence/hdb-36/receipt.json`, con veredicto por criterio
(`PASS`/`FAIL`/`NOT_RUN` honesto por caso) atribuido al HEAD de
código.
