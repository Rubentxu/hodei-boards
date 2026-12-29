# HDB-299 — Recuperar el volumen privado sin perder tareas (KUBE-14)

Ensayo en vivo y reproducible sobre un clúster **efímero** kind
`hdb299` (provider Podman), destruido al terminar junto con el
registro local. El runner
[`run_backup_exercise.py`](run_backup_exercise.py) ejecuta la
secuencia completa y escribe [`receipt.json`](receipt.json) con los
25 checks, los comandos exactos, las mediciones y los negativos.
El Job de mantenimiento versionado vive en
[`deploy/backup-job/`](../../deploy/backup-job/) (manifiesto
`volume-jobs.yaml` + payload Python `volume_job.py`); este ensayo
lo ejercita tal cual, sin forks. Sin carril PipelineK a propósito,
como en HDB-297: el ensayo crea y destruye infraestructura.

## Comando reproducible (sin secretos)

```sh
CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \
  python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
  --receipt target/hdb279-receipt.json
python3 compat/evidence/hdb-299/run_backup_exercise.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --build-receipt target/hdb279-receipt.json
```

El runner exige `MemAvailable >= 20 GiB` antes de crear el clúster,
construye la imagen OCI de la app (Dockerfile HDB-285,
`--pull=never`) desde el binario build-once, la publica **por
digest** en un `registry:2` local y también publica por digest la
imagen de mantenimiento (`python:3.12-slim`, con `sqlite3`
comprobado dentro de la imagen): nada sale de loopback/red kind.

## Plataforma realmente usada

| Pieza | Valor ejercitado |
| --- | --- |
| kind / nodo | kind v0.33.0, nodo `kindest/node` v1.37.0, containerd 2.3.4, un solo nodo control-plane |
| Provider | Podman (`KIND_EXPERIMENTAL_PROVIDER=podman`) |
| CNI | **kindnetd** (el de por defecto de kind); acceso del operador por port-forward |
| Volumen | Provisioner local-path de kind (StorageClass `standard`, `rancher.io/local-path`, binding `WaitForFirstConsumer`); claims `ReadWriteOncePod` 1Gi |
| Registro | `registry:2` en la red `kind` con alias `registry` + loopback en el host; pull por digest vía mirror containerd |
| Admisión | PodSecurity `enforce=restricted` en el namespace de la app (el Job cumple el mismo perfil) |
| Herramientas | kubectl v1.38.0, helm v4.3.3, podman 6.2.1, openssl 4.1.1 (host), `cryptography` 50.0.0 en el host del ejercicio |

## Secuencia ejercitada

1. **Siembra confirmada** por túnel: `TASK-1` creada con criterio
   de aceptación (201), evidencia `pass` del criterio registrada
   (200), claim para `hdb299-agent` con TTL 3600 (200, generación
   1), `TASK-2` creada (201) y, vía exec del CLI en el pod,
   `task execution demo` que deja journal real en SQLite
   (4 operaciones confirmadas, 4 filas de auditoría, 16 recibos).
   Snapshot previo por API de tarea, evidencia y elegibilidad.
2. **Parada del escritor**: `scale --replicas=0` verificado sin
   pods (3,4 s). Una escritura intentada durante la parada no
   llega a ningún servicio (sin endpoints) y no se acepta.
3. **Respaldo**: el Job `hdb299-backup` (claim en solo lectura)
   copia el árbol con copia consistente de SQLite (trío WAL
   recuperado en el scratch + API de respaldo), genera
   `MANIFEST.json` (6 ficheros) y `backup.tar.gz`
   (SHA-256 `a946413a…92d7d7`, 9227 bytes). La copia sale del
   clúster por `kubectl exec` al host; el SHA-256 extraído coincide
   con el anunciado por el Job.
4. **Cifrado en el host** (ver «Cifrado» abajo): verificación del
   manifiesto en el host (integridad SQLite ok) y cifrado
   AES-256-GCM con clave efímera de 32 bytes generada en el proceso
   del runner (nunca enviada al clúster; el recibo guarda solo su
   huella SHA-256 `5b6d6f5b…41149987`). Cifrado:
   `9467a715…1b4b7d5`, 9255 bytes.
5. **Negativos (AC2)** — ver abajo.
6. **Restauración** a PVC nuevo `boards-hodei-boards-data-restored`
   (misma clase `standard`, `ReadWriteOncePod`): el host descifra y
   reverifica SHA-256 y manifiesto antes de que nada entre en el
   clúster; el Job de restauración repite las guardas (SHA-256 del
   tar, destino vacío, extracción sin escapes, manifiesto,
   `integrity_check`) e instala solo tras pasarlas
   (`RESTORE_OK files=6`).
7. **Fidelidad en el PVC restaurado** (antes de desplegar): la
   inspección del payload compara SHA-256 fichero a fichero
   (tarea y evidencia idénticos a los del respaldo, sin
   `-wal`/`-shm` ni `*.mutex`) y digests del journal idénticos a
   los del respaldo: `operations` 4 filas seq máx. 4, `audit_outbox`
   4/4, `operational_receipts` 16, leases conservados.
8. **Reconciliación antes de escribir**: `helm upgrade` con
   `persistence.existingClaim=boards-hodei-boards-data-restored`
   y `bootstrap=false`; por túnel, tarea 1 con título/descripción/
   estado/criterios idénticos al snapshot previo (cero
   discrepancias), evidencia presente (`producer=hdb299-exercise`,
   `result=pass`), elegibilidad con titular `hdb299-agent` y
   generación 1 (las mismas sembradas) y tarea 2 legible. Solo
   entonces se acepta escritura: tarea nueva creada (201) y
   releída.
9. **Original intacto**: al terminar, el PVC original conserva la
   tarea y los digests del journal idénticos al respaldo.

## Mediciones (recibo: `measurements`)

- **RTO = 119,8 s**: desde la invocación de `scale --replicas=0`
  (`2026-12-29T22:26:22Z`) hasta la reconciliación en verde sobre
  el PVC restaurado (`22:28:22Z`). La ventana incluye los
  ejercicios negativos AC2 ejecutados con el escritor parado;
  subfases: parada verificada en 3,4 s, tar extraído y verificado
  en el host 35 s tras la parada, Jobs de restauración terminados
  a los 108 s.
- **RPO = 0 s para escrituras confirmadas**: las 5 escrituras
  confirmadas hasta T (creación de TASK-1, evidencia, claim,
  creación de TASK-2 y demo de journal) sobrevivieron al ciclo
  completo (reconciliadas por API y por digest en el PVC
  restaurado). La escritura intentada durante la parada fue
  imposible (sin servicio), no se aceptó y no corrompió el
  original, verificado intacto por digest.

## Negativos (AC2)

- **Copia cifrada corrupta**: un byte alterado en el cifrado lo
  rechaza la etiqueta GCM en el host (`InvalidTag`); el PVC destino
  `…-data-neg1` queda sin fichero alguno (inspección: `files=[]`)
  y el despliegue no se reabre (sigue `replicas=0` sobre el claim
  original).
- **Tar corrupto en el Job**: un byte alterado en el tar en claro
  llega al Job de restauración, que rechaza por SHA-256 esperado
  (`RESTORE_REJECTED reason=sha256-mismatch`, exit 1) sin instalar
  nada; el destino sigue vacío y el servicio sin reabrir.
- **Destino ocupado**: un PVC con centinela (`SENTINEL.txt`,
  SHA-256 `eb9bb6f6…aa74`) rechaza el tar bueno
  (`destination-occupied`, exit 1); tras el intento el destino
  conserva solo el centinela, byte a byte, y el original queda
  intacto.

## Cifrado: mecanismo real

**El cifrado corre en el host del ejercicio, no dentro del Job.**
Comprobado en vivo: la imagen de mantenimiento `python:3.12-slim`
no trae el módulo `cryptography` (`ModuleNotFoundError` al
importarlo dentro de la imagen) y el `openssl` de esa imagen no
ofrece AEAD vía `enc`. Por tanto el Job produce el tar con su
manifiesto, la copia sale en claro por el canal local de
`kubectl exec` (nodo kind en el propio host), el host verifica el
manifiesto y cifra con AES-256-GCM (clave efímera de 32 bytes,
nonce de 12 bytes antepuesto, AAD `hdb299-backup-v1`). La clave
nunca entra en el clúster ni en el repositorio; su huella y los
SHA-256 de tar y cifrado constan en el recibo. Esto está declarado
como límite en [`deploy/backup-job/README.md`](../../deploy/backup-job/README.md):
un cifrado en el Job exigiría imagen de mantenimiento propia con
`cryptography` fijada por digest.

## Limpieza (verificada en el recibo y fuera de él)

El runner destruye en `finally`: `kind delete cluster --name
hdb299`, `podman rm -f hdb299-registry`, borra los tags locales de
imagen de la app y del mantenimiento (local, loopback, alias kind)
y elimina su directorio de trabajo (copias en claro, cifrado y
clave efímera). Comprobación independiente tras la pasada final:
`kind get clusters` sin `hdb299`, sin contenedores `hdb299*` y sin
tags `hdb299` en podman, y sin directorios de trabajo del ensayo
en el temporal. La red `kind` de Podman es infraestructura
compartida del provider: queda en pie a propósito; el recibo
constata que ya no tiene contenedores adjuntos de este ensayo
(0 en esta pasada). Nada de esta infraestructura queda viva.

## NOT_RUN y límites

- **Cifrado dentro del Job: NOT_RUN** — mecanismo real arriba
  (host, AES-256-GCM; el tar cruza pod→host en claro por exec
  local).
- **CSI RWOP en el driver (NodePublish single-writer): NOT_RUN** —
  no hay CSI en este stack (misma frontera que HDB-297); la
  exclusión ejercitada es parada verificada + montaje único RWOP.
- **Binding `WaitForFirstConsumer`**: los claims nuevos de kind
  quedan `Pending` hasta que un pod consumidor los monta; el
  ensayo lo deja constatado (evento `WaitForFirstConsumer`) y la
  unión se verifica a través de los pods Job que los montan.
- **Cilium u otro CNI, perfil de equipo (HDB-293), clúster
  multi-nodo, registro externo, provider docker: NOT_RUN** — solo
  kindnetd + perfil privado + podman, como en HDB-297.
