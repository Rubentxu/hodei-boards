# Operación de Hodei Boards alojado (OPS-01, perfil parcial)

Esta guía describe la instalación, el respaldo y la recuperación de una
instancia de equipo de Hodei Boards desde su imagen OCI y su chart de
Helm. Es un **perfil parcial instalable**: instala y opera el servicio
con capacidades declaradas, sin afirmar paridad completa con
Backlog.md. La certificación de paridad completa corresponde a PAR-20
(HDB-28) y no se hereda aquí; el manifiesto
[`deploy/install-manifest.json`](../install-manifest.json) lo declara.

## Imagen OCI

Hay dos rutas al mismo artefacto:

- **Build completo desde código** (multi-etapa, necesita red hacia
  crates.io salvo caché pre-sembrada):

  ```sh
  podman build -f deploy/oci/Dockerfile -t hodei-boards:0.1.0 .
  ```

- **Imagen runtime desde el binario release** (la que ejercita la
  evidencia reproducible de HDB-36):

  ```sh
  cargo build --offline --release -p hodei-boards
  mkdir -p /tmp/boards-img
  cp "$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/hodei-boards" /tmp/boards-img/
  podman build -f deploy/oci/Dockerfile.runtime -t hodei-boards:0.1.0 /tmp/boards-img
  ```

La imagen ejecuta `hodei-boards browser --host 0.0.0.0 --port 6420`
como usuario sin privilegios (uid 10001) con el directorio de datos en
`/var/lib/hodei-boards`. Si ese directorio está vacío, el entrypoint
inicializa primero un proyecto local vacío
(`hodei-boards init "Hodei Boards" --defaults --no-git`), de modo que
una instalación limpia arranca sin pasos manuales; si el directorio ya
contiene un proyecto, se sirve tal cual. La sonda de salud de la
imagen (`HEALTHCHECK`) usa `busybox wget` contra `/healthz`. Ese directorio contiene la raíz del proyecto:
el árbol `backlog/` (fuente canónica) y `.hodei-boards/` (estado
operacional). El cliente web va embebido en el binario; no hay
ficheros de assets separados que instalar. Al arrancar no se requieren
Artifacts, Factory ni grafo: el servicio local funciona sin ellos y lo
declara en `GET /api/capabilities`.

```sh
podman run --rm -p 127.0.0.1:6420:6420 \
  -v boards-data:/var/lib/hodei-boards \
  hodei-boards:0.1.0
curl -fsS http://127.0.0.1:6420/readyz
curl -fsS http://127.0.0.1:6420/api/capabilities
```

Ningún secreto va dentro de la imagen: la credencial, cuando exista,
llega por volumen, por el entorno inyectado desde un Secret de
Kubernetes (SecretRef) o por el contrato externo de Hodei Authz. El
binario no lee credenciales de su imagen ni de estos documentos.

## Chart de Helm

El chart vive en [`deploy/helm/hodei-boards/`](../helm/hodei-boards/)
y define **solo el perfil privado**: un escritor, imagen fijada por
digest, volumen retenido y acceso por túnel. Su
[`values.schema.json`](../helm/hodei-boards/values.schema.json)
rechaza cualquier otra combinación (segunda réplica, capacidades
alojadas, `LoadBalancer`, políticas desactivadas, etiquetas de imagen
o secretos montados), así que por valores no puede describir un
despliegue que el binario no sirve. No contiene credenciales:
`authz.existingSecret` queda vacío en este perfil y ningún secreto
se monta; Hodei Authz (`hodei-authz =0.1.2`, `hodei-authz-axum =0.2.1`)
sigue siendo **contrato externo documentado**. La red queda denegada
en ambos sentidos (`NetworkPolicy` sin reglas) y el operador entra
por `kubectl port-forward`. Los recursos van por valores
(`requests`/`limits`).

El modelo es de **un solo escritor**: el chart rechaza
`replicaCount != 1`, porque la alta disponibilidad sin exclusión de
escritores demostrada no está soportada, y fija la estrategia
`Recreate`. Sin operador/CRD y sin base de datos global: la
persistencia es propia de esta instancia (PVC `ReadWriteOncePod` en
`/var/lib/hodei-boards`, anotado `helm.sh/resource-policy: keep` para
conservarse tras `helm uninstall`).

Arranque compartido: el script de arranque del contenedor vive en el
helper `hodei-boards.startupScript` del chart. En un volumen vacío
solo inicializa un proyecto cuando `bootstrap=true`; con datos
parciales falla sin escribir; sin proyecto y sin bootstrap se niega a
arrancar. La entrada de la imagen OCI debe converger a ese mismo
script para que chart e imagen no deriven.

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

## PipelineK

El pipeline local ([`pipeline.kts`](../../pipeline.kts)) incluye las
etapas `ops-chart` —que ejecuta
`python3 deploy/helm/validate_chart.py`: lint estricto, los tres
renders del perfil privado con validación estricta de esquemas y el
rechazo de las nueve variantes inválidas— y `ops-image` (build OCI
runtime desde el binario release), además de las suites del workspace.
La evidencia
reproducible es `compat/runner/hdb36_receipt.py` →
`compat/evidence/hdb-36/receipt.json`, con veredicto por criterio
(`PASS`/`FAIL`/`NOT_RUN` honesto por caso) atribuido al HEAD de
código.
