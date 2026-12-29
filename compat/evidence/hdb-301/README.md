# HDB-301 — Actualización y vuelta atrás del chart (KUBE-15)

Ensayo en vivo y reproducible sobre un clúster **efímero** kind
`hdb301` (provider Podman), destruido al terminar junto con el
registro local. El runner
[`run_upgrade_exercise.py`](run_upgrade_exercise.py) ejecuta la
secuencia completa y escribe [`receipt.json`](receipt.json) con
los 30 checks, los comandos exactos, los digests de las tres
builds de laboratorio y el snapshot de contenido de cada
transición. Reutiliza el arnés de HDB-297 (kind, `registry:2`
local, chart privado, PVC `ReadWriteOncePod` local-path,
port-forward) y el mecanismo de HDB-299 (Job de mantenimiento
`deploy/backup-job/`, respaldo con manifiesto y restauración a
PVC nuevo); no modifica la evidencia de 297 ni de 299. Sin
carril PipelineK a propósito, como en 297/299: el ensayo crea y
destruye infraestructura.

## Comando reproducible (sin secretos)

```sh
CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \
  python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
  --receipt target/hdb279-receipt.json
python3 compat/evidence/hdb-301/run_upgrade_exercise.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --build-receipt target/hdb279-receipt.json
```

El runner exige `MemAvailable >= 20 GiB` antes de crear el
clúster (en esta pasada: 70 794 376 kB) y construye las imágenes
**en serie** con `--pull=never`. Nada sale de loopback/red kind:
el registro es un `registry:2` local y todo se publica y se tira
**por digest**.

## Plataforma realmente usada

| Pieza | Valor ejercitado |
| --- | --- |
| kind / nodo | kind v0.33.0, nodo `kindest/node` v1.37.0, containerd 2.3.4, un solo nodo control-plane |
| Provider | Podman (`KIND_EXPERIMENTAL_PROVIDER=podman`) |
| CNI | kindnetd (el de por defecto de kind); acceso del operador por port-forward |
| Volumen | Provisioner local-path de kind (StorageClass `standard`, `rancher.io/local-path`); claims `ReadWriteOncePod` 1Gi |
| Registro | `registry:2` en la red `kind` con alias `registry` + loopback en el host; pull por digest vía mirror containerd |
| Admisión | PodSecurity `enforce=restricted` en el namespace de la app |
| Herramientas | kubectl cliente v1.38.0, helm v4.3.3, podman 6.2.1 (ver `host` en el recibo) |

## Dos builds de laboratorio identificadas (más la incompatible)

Las tres imágenes de app se construyen en serie desde el mismo
binario build-once —SHA-256
`0fb75a24f113089f970a328678d668b279438f5030ef66a9eb51fba11f958901`,
fuente `7ae857775e6c…`— y se diferencian solo por una capa final
añadida (`LABEL`/`ENV lab301.*` tras las capas base cacheadas;
los Dockerfile generados quedan versionados como
[`Dockerfile.lab301-nminus1.txt`](Dockerfile.lab301-nminus1.txt),
[`Dockerfile.lab301-n.txt`](Dockerfile.lab301-n.txt) y
[`Dockerfile.lab301-bad.txt`](Dockerfile.lab301-bad.txt)). Son
tres manifiestos distintos por digest, construidos por separado;
ninguna es la otra renombrada, y la identidad del binario común
queda declarada, no disimulada.

| Build | Digest de manifiesto | Esquema de laboratorio |
| --- | --- | --- |
| N−1 | `sha256:3e3a5441e836b27190bfb5dc90bd991f771a170ee8682ea876b801dd139eb28c` | 1, compatible |
| N | `sha256:67e170122fca728b230a2de4e6bc1f33a37ba93ac526090fa2fabe21f7dc5464` | 1, compatible |
| Mala (fallo controlado) | `sha256:c0daacf4eb3edd8fc03addaff26aa6699f9ccd8ef5f3b0c7ff23ac77fde26edb` | 2, incompatible (envoltorio de laboratorio, abajo) |
| Mantenimiento (HDB-299) | `sha256:65372a275caf83b5ec18958dff902c46ee84f8a3199210f158dd160e7d14ba23` | — |

## Esquema: el mecanismo real del producto

Localizado en el código por el propio runner
(`schema_mechanism_identified`, con SHA-256 de los ficheros en el
recibo):

- La store local SQLite del perfil privado **no tiene marcador
  de versión de esquema**: no hay `PRAGMA user_version` en
  `crates/hodei-boards-store/src/sqlite/connection.rs`; el
  esquema es `CREATE TABLE IF NOT EXISTS` (10 tablas) más dos
  migraciones de columna in situ (`migrate_writer_leases`,
  `migrate_operations_payload`).
- Los registros de evidencia sí llevan guarda estricta:
  `EVIDENCE_SCHEMA_VERSION=1`
  (`crates/hodei-boards-core/src/evidence.rs`).
- La store Postgres declara `CURRENT_SCHEMA_VERSION=2` con
  rechazo si el dato es más nuevo que el binario
  (`postgres/migrate.rs`), pero **no** está cableada en el
  perfil privado.
- Huella real de la DB sembrada (del tar del respaldo, en el
  host): `PRAGMA user_version=0`, 11 tablas (incl. `sqlite_sequence`),
  huella de esquema
  `355ea813a1452eed1367b05efd4eeee9b6966f2d11c5545f7a780db979f5480c`.
- `GET /api/capabilities` no expone ninguna clave de esquema en
  esta versión (las claves `*schema*` recolectadas fueron `[]`
  en todas las fases, idénticas entre builds).

Como N−1 y N comparten binario, comparten esquema por
construcción; las etiquetas de laboratorio `lab301.schema=1`
declaran esa compatibilidad. La incompatibilidad de laboratorio
es fabricación declarada (ver «Fallo controlado»): el producto
no tiene hoy guarda de esquema SQLite que disparar.

## Secuencia ejercitada y resultado por transición

Siembra en N−1 (confirmada por túnel): `TASK-1` con criterio de
aceptación, evidencia `pass` (`producer=hdb301-exercise`), claim
para `hdb301-agent` (generación 1), `TASK-2` y demo de journal
vía CLI en el pod (4 operaciones, 4 filas de auditoría). Snapshot
de referencia: tarea 1, tarea 2, evidencia y elegibilidad por
API; su SHA-256 canónico (sin la clave `claim` de la siembra) es
`e526cfdc5b322d17e6077eaa13d21f933cb8ccc802448cb59111d0accf7ecdab`
en **todas** las fases posteriores (igualdad completa del
snapshot, no solo de campos).

1. **Instalación N−1**: chart privado con `bootstrap=true`; el
   PVC creado por el chart (`boards-hodei-boards-data`, UID
   `f778def7-20ca-4c94-a324-e296f21e899a`, volumen
   `pvc-f778def7-…`) nace con la anotación
   `helm.sh/resource-policy: keep` — la política *keep* del
   chart, verificada también por
   `deploy/helm/validate_chart.py` (195/195, corrida registrada
   en `receipt.json` en `chartValidation` y `host.chartValidation`
   con comando, rc y passed/failed) sin cambios en el chart.
2. **Upgrade N−1 → N sobre el mismo PVC** (`bootstrap=false`):
   rollout Ready, imagen = digest de N, y el PVC conserva UID y
   volumen (reenganche sin recrear). Relectura por túnel:
   título, descripción, estado, criterios, evidencia, titular y
   generación del claim idénticos; snapshot completo igual.
3. **Rollback compatible N → N−1**: `helm rollback boards 1
   --wait` (la revisión de instalación). Rollout Ready, la
   imagen del despliegue vuelve al **digest anterior de N−1**
   (`sha256:3e3a5441…`), el mismo PVC (UID sin cambios) y la
   relectura es idéntica al snapshot previo al upgrade, SHA-256
   incluido. Se vuelve a subir a N antes de la fase de fallo.
4. **Respaldo previo al fallo** (mecanismo HDB-299): escritor
   parado y verificado sin pods; Job de respaldo en solo lectura
   → tar `ae31cdbcb19bded77e314d857b005bd50728083e2cfc71e4a16ef5b7c8e0b852`
   (6 ficheros, manifiesto verificado en el host, integridad
   SQLite `ok`) cifrado AES-256-GCM en el host (`d1aaadce…`,
   9280 bytes; clave efímera nunca enviada al clúster). La
   inspección del PVC original (`inspect`) fija hashes de tarea
   (`876aa280…`) y evidencia (`a4701601…`) y digests del journal.
5. **Fallo controlado** (abajo): el upgrade falla sin dejar
   servicio ambiguo y el PVC original queda intacto, probado por
   inspección posterior (tarea, evidencia y journal idénticos a
   la fase 4).
6. **Restauración en otro PVC**: PVC nuevo
   `boards-hodei-boards-data-restored` (`ReadWriteOncePod`,
   clase `standard`); el host descifra y reverifica el SHA-256
   antes de que nada entre; el Job de restauración repite las
   guardas (SHA-256 del tar, destino vacío, manifiesto,
   integridad) e instala (`RESTORE_OK files=6`). La inspección
   del PVC restaurado coincide fichero a fichero y en digests
   del journal con el respaldo.
7. **Reconciliación antes de escribir**: `helm upgrade` con
   `persistence.existingClaim=…-data-restored`, imagen N y
   `bootstrap=false`; por túnel el contenido reconcilia sin
   discrepancias y con el snapshot completo idéntico. Solo
   entonces se acepta escritura: `TASK-3` creada (201) y releída.
8. **Desinstalar no destruye datos**: `helm uninstall boards`
   retira el despliegue, pero el PVC creado por el chart
   **permanece** `Bound` con el mismo UID/volumen por la
   anotación `keep` (el chart ya la traía; no hubo que corregir
   nada), y la inspección posterior a la desinstalación
   confirma tarea, evidencia y journal intactos. El PVC
   restaurado (creado a mano, no por Helm) también sigue ahí.

## Fallo controlado: mecanismo exacto

La receta incompatible es fabricación de laboratorio **declarada**,
no código de producto: la imagen mala lleva un envoltorio shell
en `/usr/local/bin/hodei-boards` que, si el marcador horneado
`/usr/local/share/hodei-boards/lab-schema.txt` declara
`status=incompatible`, imprime `LAB301_SCHEMA_GUARD: laboratory
build declares lab schema 2 (incompatible); … refusing to start;
volume untouched` y sale con código 1 sin tocar el volumen; en
otro caso ejecuta el binario real (`hodei-boards.real`, mismo
SHA-256). El texto completo del envoltorio está en el runner
(`LAB_WRAPPER`) y el Dockerfile generado en
[`Dockerfile.lab301-bad.txt`](Dockerfile.lab301-bad.txt).

Resultado observado: `helm upgrade --wait --timeout=150s` a la
build mala devuelve **rc=1** (`UPGRADE FAILED: … Available: 0/1 …
context deadline exceeded`), el log del pod lleva la línea de la
guarda, el despliegue queda con 0 réplicas disponibles y el
túnel nunca alcanza `/readyz` (`connection refused`): el
servicio no está en estado ambiguo — no sirve, no escribió
nada, y la vía de recuperación ejercitada es la restauración en
otro PVC de las fases 6–7. El PVC original conserva tarea,
evidencia y digests del journal byte a byte (fase 5).

## Limpieza (verificada en el recibo y fuera de él)

El runner destruye en `finally`: `kind delete cluster --name
hdb301`, `podman rm -f hdb301-registry`, borra los tags locales
de las tres builds de app y del mantenimiento (local, loopback,
alias kind) y elimina su directorio de trabajo (tar en claro,
cifrado y clave efímera). Comprobación independiente tras la
pasada: `kind get clusters` sin `hdb301` (ningún clúster),
`podman ps`/`images` sin nombres ni tags `hdb301`, y la red
`kind` de Podman —infraestructura compartida del provider— en
pie con **0 contenedores** adjuntos (`containers: {}`), intacta
a propósito.

## NOT_RUN y límites

- **Upgrade entre dos binarios Rust reales (dos revisiones):
  NOT_RUN** — N−1/N son builds de laboratorio del mismo binario
  diferenciadas por etiquetas OCI, como permite la ficha para la
  primera versión; una migración entre binarios distintos queda
  fuera de este ensayo.
- **Guarda de producto ante esquema SQLite más nuevo: NOT_RUN**
  — el producto no tiene marcador/guarda equivalente en la store
  local (arriba); la incompatibilidad es el simulador declarado.
- **Esquema Postgres** (`CURRENT_SCHEMA_VERSION=2`):
  **NOT_RUN**; el perfil privado usa la store local SQLite.
- **Cifrado dentro del Job: NOT_RUN** — mismo límite que
  HDB-299 (host, AES-256-GCM; el tar cruza pod→host en claro por
  exec local).
- **CSI RWOP en el driver, Cilium u otro CNI, perfil de equipo,
  clúster multi-nodo, registro externo, provider docker:
  NOT_RUN** — solo kindnetd + perfil privado + podman, como en
  HDB-297/299.
