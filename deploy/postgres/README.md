# PostgreSQL externo del perfil alojado (HDB-286 / KUBE-20)

Esta guía declara qué reside en Git o en ficheros y qué en el
journal/PostgreSQL, y cómo se opera la instancia externa: TLS
verificado, migrador exclusivo, roles separados, versionado de
esquema y comportamiento ante fallos. La implementación vive en
`crates/hodei-boards-store` (feature `hosted-postgres`, módulos
`postgres::migrate` y `postgres::connection`) y se invoca desde el
paso operativo común `hodei-boards postgres plan|migrate|observe|ready`
(`crates/hodei-boards/src/postgres_cycle.rs`).

## Qué reside dónde

| Dato | Residencia | Autoridad |
|---|---|---|
| Tareas, documentos y decisiones del backlog | Markdown en el árbol Git del proyecto | Git (el journal nunca confirma una mutación canónica por sí solo) |
| Estado operativo local (perfil local) | SQLite en `.hodei-boards/operational-state`, fuera del árbol canónico | Fichero local; no es autoridad cruzada |
| Journal de operaciones (preparación, confirmación, payloads conservados, receipts) | PostgreSQL: `operations`, `operational_receipts` | PostgreSQL (perfil alojado) |
| Coordinación de escritor único | PostgreSQL: `writer_leases` (generaciones con fencing `SELECT ... FOR UPDATE`) | PostgreSQL |
| Cabezas confirmadas y proyecciones reconstruibles | PostgreSQL: `confirmed_heads`, `projection_heads`, `projection_entries` | PostgreSQL (derivadas; se reconstruyen desde el journal) |
| Outbox de auditoría | PostgreSQL: `audit_outbox` | PostgreSQL (deduplicado por identidad) |
| Versión de esquema y checksums | PostgreSQL: `schema_migrations` | PostgreSQL (escrita solo por el migrador; runtime y observer solo lectura) |
| Registro de equipo del proceso `serve-team` (proyectos/fuentes/vistas por cuenta) | Memoria del proceso, sembrada desde la configuración al arrancar | Volátil por diseño declarado en HDB-281; su persistencia externa es trabajo posterior y no se disimula aquí |
| Secretos (contraseñas, certificados, tokens) | Solo en el despliegue (variables de entorno / almacén de secretos) | Nunca en Git ni en el journal |

Regla de oro: Git manda en el contenido canónico; el journal
registra intenciones y resultados observados y se reconcilia
contra el árbol, sin atomicidad Git+SQL fingida. Borrar el
journal no borra tareas; reconstruir proyecciones no repite
ejecuciones (la deduplicación por identidad se conserva).

## Roles separados: migración, aplicación y observación

Tres roles de login, sin superuser, cada uno con su variable de
entorno y su paso operativo:

- `hodei_migrator` (identidad de migración): único con `CREATE`
  sobre el esquema. Ejecuta las migraciones versionadas (DDL + fila
  en `schema_migrations`, en la misma transacción) bajo lock
  advisory exclusivo. Variable: `HODEI_BOARDS_PG_MIGRATOR_URL`.
- `hodei_runtime` (identidad de aplicación): `SELECT/INSERT/UPDATE/DELETE`
  sobre las tablas del journal y `USAGE` sobre sus secuencias. Sin
  `CREATE` en el esquema: el servidor rechaza su DDL (SQLSTATE 42501).
  Tampoco tiene DML sobre `schema_migrations` (solo `SELECT`): el
  historial de esquema lo escribe exclusivamente el migrador.
  Variable: `HODEI_BOARDS_PG_APP_URL`.
- `hodei_observer` (identidad de observación): solo `SELECT` sobre
  las tablas del journal, sin DDL ni DML. Alimenta `plan` y
  `observe`. Variable: `HODEI_BOARDS_PG_OBSERVER_URL`.

Alta y grants: [`roles.sql`](roles.sql), ejecutado como
superusuario con las tres contraseñas por variable de psql
(`hb_migrator_password`, `hb_runtime_password`,
`hb_observer_password`). Orden: roles → migrar con el rol migrador →
servir con el rol runtime y observar con el rol observer. El script
es re-ejecutable: los privilegios por defecto cubren las tablas que
cree el migrador en migraciones futuras, salvo `schema_migrations`,
que es la excepción: `roles.sql` revoca explícitamente su DML a
`hodei_runtime` cuando la tabla existe y el paso `postgres migrate`
repite la revocación al crearla o al ejecutarse sobre un historial ya
al día; el observer conserva solo `SELECT`.

La separación se hace cumplir también en código y en el paso
operativo: `postgres migrate` exige `CREATE` (rechaza runtime y
observer antes de cualquier DDL); `postgres ready` exige la
identidad de aplicación sin `CREATE` y con DML (rechaza migrador y
observer); `postgres plan`/`observe` exigen una identidad de solo
lectura (rechazan migrador por DDL y runtime por DML). La apertura en
modo runtime (`connect_runtime_tls` / `from_pool_runtime`) no emite
ningún DDL y falla cerrada si el esquema no está a la versión
requerida, si una migración está en curso, si un checksum no
coincide o si el rol conectado podría crear objetos (señal de que
se está usando el rol migrador como runtime).

## TLS verificado

Las instancias externas se abren con los constructores `*_tls`,
que exigen `sslmode=verify-full` (cadena válida contra
`sslrootcert` y nombre de host comprobado) antes de conectar;
cualquier modo más débil (`prefer`, `require`, `verify-ca`,
`disable`) se rechaza sin intentar conexión. No hay fallback a
texto claro.

```text
postgres://hodei_runtime:<secreto>@db.interno:5432/hodei_boards?sslmode=verify-full&sslrootcert=/etc/pki/tls/certs/hodei-ca.crt
postgres://hodei_migrator:<secreto>@db.interno:5432/hodei_boards?sslmode=verify-full&sslrootcert=/etc/pki/tls/certs/hodei-ca.crt
```

Excepción deliberada: las instancias efímeras de pruebas en
loopback usan `sslmode=disable` con los constructores planos; son
desechables, sin datos, y nunca un objetivo de despliegue. Los
constructores planos `connect`/`from_pool` conservan la semántica
histórica de migrador para llamantes existentes.

## Migraciones y versionado

- La versión registrada vive en `schema_migrations`
  (`version`, `name`, SHA-256 de las sentencias, `applied_at`).
  Versión actual: **2** (v1 = tablas base del journal, incluidas
  las columnas reparadoras históricas; v2 = índices de consulta).
- El paso operativo común es `hodei-boards postgres migrate`: toma
  el lock advisory de sesión, calcula el plan sin DDL, **emite el
  plan antes de ejecutar** (versión actual, objetivo, versiones y
  checksums aplicados y pendientes) y aplica solo las pendientes.
  Cada migración confirma su DDL y su fila de versión en una sola
  transacción: una migración interrumpida no deja fila, y el
  runtime sigue rechazando escrituras.
- Dos procesos de arranque pueden invocar `postgres migrate` a la
  vez: el lock serializa, el primero aplica cada versión una sola
  vez y el segundo observa un plan ya al día. Con base nueva se
  aplican v1 y v2; con versión anterior solo las pendientes,
  registrando versión y checksums.
- Los checksums aplicados se verifican en cada ejecución de
  migración, en cada plan/observación y en cada probe de readiness.
  Una divergencia (código distinto o edición manual) bloquea
  migración, aplicación y observación con salida recuperable.
- Instalación limpia: base vacía → v1 → v2.
- Upgrade desde bases sin versionar (tablas del perfil anterior,
  sin `schema_migrations`): adopción de v1 (las sentencias
  `IF NOT EXISTS` no tocan las filas) y después v2. Las filas del
  journal sobreviven; las operaciones preparadas se reconcilian
  tras el upgrade.
- Reversión: no hay migraciones «down». Para volver atrás se
  detienen los escritores, se restaura el `pg_dump` previo a la
  migración y se redespliega el binario anterior (que ignora
  `schema_migrations`). La v2 solo añade índices: un binario
  anterior tolera el esquema v2, pero el runtime nuevo exige
  exactamente la versión que conoce y falla cerrado ante una
  versión menor o mayor.
- Respaldo: mismo procedimiento `pg_dump`/`pg_restore` documentado
  en [`../oci/README.md`](../oci/README.md), añadiendo
  `schema_migrations` a la lista de tablas.

## Readiness y escritura fail-closed

`PgOperationStore::check_ready` y `hodei-boards postgres observe` /
`ready` resumen el estado del esquema: `Ready` (versión correcta,
checksums válidos, sin migración en curso), `Migrating`,
`SchemaBehind { found, expected }`, `SchemaCorrupt` o
`Unreachable`. `observe` y `ready` salen con código 1 cuando la
readiness está bloqueada e imprimen el paso recuperable (esperar al
migrador, ejecutar `postgres migrate`, restaurar el binario/dump o
revisar credenciales/TLS). Un único escritor de DDL y el lease de
escritor del journal son las dos únicas vías de escritura concurrente,
y ambas están serializadas (lock advisory y `SELECT ... FOR UPDATE`
con generación).

Ante pérdida de conexión o migración incompleta la escritura se
bloquea siempre: el error se propaga como error del store, nunca
como éxito silencioso, y no quedan filas parciales (cada método
mutante escribe en una transacción). Además, un store en modo
runtime re-verifica la versión registrada antes de cada mutación:
si el esquema retrocede tras una apertura sana, la siguiente
escritura se rechaza con `SchemaNotReady`.

La idempotencia es la misma del contrato del journal: una
identidad (clave de idempotencia) con el mismo payload reproduce
el registro almacenado —incluida la carrera concurrente entre dos
conexiones, resuelta por repliegue ante la violación de unicidad—
y con payload distinto se rechaza. Un fallo concurrente no duplica
efectos observables.

## Operación básica

```sh
# 1. Roles (como superusuario; secretos por variable, nunca en Git)
psql -X -v ON_ERROR_STOP=1 -v hb_db=hodei_boards \
  -v hb_migrator_password="$HODEI_PG_MIGRATOR_PASSWORD" \
  -v hb_runtime_password="$HODEI_PG_RUNTIME_PASSWORD" \
  -v hb_observer_password="$HODEI_PG_OBSERVER_PASSWORD" \
  -d "$ADMIN_DATABASE_URL" -f deploy/postgres/roles.sql

# 2. Plan y observación (identidad observer, solo lectura)
export HODEI_BOARDS_PG_OBSERVER_URL="postgres://hodei_observer:<secreto>@db.interno:5432/hodei_boards?sslmode=verify-full&sslrootcert=/etc/pki/tls/certs/hodei-ca.crt"
hodei-boards postgres plan
hodei-boards postgres observe

# 3. Migrar (identidad migrador, TLS verificado; emite plan y aplica
#    exactamente una vez; dos procesos de arranque pueden competir)
export HODEI_BOARDS_PG_MIGRATOR_URL="postgres://hodei_migrator:<secreto>@db.interno:5432/hodei_boards?sslmode=verify-full&sslrootcert=/etc/pki/tls/certs/hodei-ca.crt"
hodei-boards postgres migrate

# 4. Servir y comprobar readiness de aplicación (identidad runtime,
#    TLS verificado; sin DDL jamás)
export HODEI_BOARDS_PG_APP_URL="postgres://hodei_runtime:<secreto>@db.interno:5432/hodei_boards?sslmode=verify-full&sslrootcert=/etc/pki/tls/certs/hodei-ca.crt"
hodei-boards postgres ready
```

Los comandos aceptan `--plain` (por defecto) y `--json` (objetos
versionados; en `migrate` se emite primero el evento `plan` y después
el `result`). Las credenciales solo viajan por las variables de
entorno anteriores: nunca por argumentos, informes ni logs. Un host
no loopback exige `sslmode=verify-full`; loopback admite texto claro
solo para instancias efímeras de prueba o despliegues locales, nunca
como objetivo externo. Salida recuperable: código 1 con `recovery:`
cuando faltan credenciales, el rol no corresponde, la política TLS
rechaza la URL, hay deriva de esquema, el esquema está atrás, una
migración está en curso o la base no responde; el esquema y la
readiness quedan bloqueados hasta corregir la causa.

## Punto de corte común y PITR (HDB-292 / KUBE-21)

Un punto de corte común liga la revisión del proyecto (Git y
ficheros, cuya autoridad es el árbol: commit confirmado y valor
de la referencia) con el estado del journal PostgreSQL en el
mismo instante: filas de `schema_migrations` (versión y
checksums), cabeza confirmada (`confirmed_heads`), auditoría
(`audit_outbox`), claims/recibos (`operational_receipts`,
`writer_leases`) y la posición WAL (`pg_current_wal_lsn`) que el
operador usa como objetivo de recuperación. En código:
`postgres::cut::CommonCut`, capturado con
`PgOperationStore::capture_common_cut` (solo lectura) y verificado
con `verify_expected_cut`; un store runtime ligado con
`connect_runtime_with_expected_cut` re-verifica el corte antes de
cada mutación.

Queda fuera del corte, declarado: el registro en memoria del
proceso `serve-team` (HDB-281) no reside aún en este journal, así
que el corte no lo cubre hasta que esa composición aterrice. El
corte tampoco finge atomicidad Git+SQL: la captura es coherente
porque el procedimiento pausa a los escritores alrededor de la
captura y de la copia base.

### Procedimiento del operador externo

Requisitos previos en la instancia origen: `wal_level = 'replica'`
y `archive_mode = 'on'` con un destino de archivo local o de
objetos (`archive_command = 'cp %p <destino>/%f'` como ejemplo
mínimo; en despliegue real, volumen de archivo duradero).

```sh
# 1. Pausar escritores (detener el serving o drenar colas) y
#    crear un punto de consistencia.
psql -tAc "CHECKPOINT"

# 2. Copia base física con el WAL necesario para replay.
pg_basebackup -h db.interno -U operador -D /backups/base \
  -Fp -X fetch --no-sync

# 3. Capturar el corte común (CLAVE: escritores aún pausados).
#    PgOperationStore::capture_common_cut(source, ref)
#    -> commit/ref confirmados, schema_migrations y
#       pg_current_wal_lsn (el LSN objetivo del paso 6).
# 4. Archivar el segmento que contiene el LSN del corte y
#    registrar en el manifiesto el commit Git del proyecto y el
#    digest del árbol de ficheros en esa revisión.
psql -tAc "SELECT pg_switch_wal()"   # y esperar el archivo

# 5. Reanudar escritores. Lo escrito desde aquí no está en el
#    corte: es la pérdida potencial, medible en el paso 7.
```

Restauración PITR a un destino aislado (instancia, puerto y
directorio propios; nunca sobre el origen vivo):

```sh
cp -a /backups/base <destino>/data
touch <destino>/data/recovery.signal
cat >> <destino>/data/postgresql.auto.conf <<EOF
restore_command = 'cp <destino-archivo>/%f %p'
recovery_target_lsn = '<LSN del corte>'
recovery_target_timeline = 'latest'
recovery_target_action = 'promote'
archive_mode = 'off'
EOF
pg_ctl -D <destino>/data -l <destino>/pg.log -w start
# Esperar a que pg_is_in_recovery() sea false (promoción).
```

### Verificación tras restaurar y puerta por discordancia

Antes de habilitar escritores sobre el destino restaurado:

1. Cruzar el journal restaurado con el manifiesto del corte:
   `schema_migrations` intacto, cabeza confirmada igual al
   commit/ref del proyecto en el corte, filas de auditoría y
   claims/recibos presentes hasta el corte y ausentes después
   (esa ausencia es la pérdida observada: se enumera, no se
   estima), y el árbol de ficheros del proyecto en la revisión
   del corte con su digest esperado.
2. Abrir el runtime ligado al corte
   (`connect_runtime_with_expected_cut`) y ejecutar
   `verify_expected_cut`. Si la revisión del proyecto y la del
   journal discordan (por ejemplo, el journal restaurado a otra
   revisión que el árbol, o un historial de esquema que no
   casa), la verificación y cualquier escritura devuelven
   `RevisionDiscordant` (o `SchemaNotReady` /
   `MigrationChecksumMismatch` según el caso) aunque PostgreSQL
   responda y `check_ready` diga `Ready`: el rechazo ocurre
   antes de abrir transacción, sin filas parciales. No habilitar
   escritores hasta recapturar un corte común que case.

Este procedimiento extiende la reversión por `pg_dump` de la
sección anterior: `pg_dump` restaura al instante de la copia
lógica; el PITR con copia base + WAL archivado restaura a un
LSN exacto y permite medir qué escrituras posteriores al corte
se pierden.

## Evidencia reproducible

```sh
python3 compat/runner/hdb286_receipt.py
python3 compat/runner/hdb292_receipt.py
# HDB-426: fases reales de plan, instalación limpia, upgrade v1->v2,
# dos sesiones concurrentes, deriva, credenciales/roles e interrupción
HDB426_TEST_DATABASE_URL="postgres://postgres@127.0.0.1:<puerto>/postgres" \
cargo test --offline -p hodei-boards-store --features hosted-postgres \
  --lib postgres_migration_cycle_phases -- --nocapture
cargo test --offline -p hodei-boards --features hosted-postgres --lib \
  postgres_cycle -- --nocapture
```

El runner levanta un PostgreSQL efímero (`initdb`/`pg_ctl` bajo
`/tmp`, puerto efímero, parada y borrado al terminar; sin red
externa ni secretos), ejecuta las suites unitarias y de
integración del perfil alojado —incluida la fase TLS en vivo con
una CA local de pruebas— y escribe
`compat/evidence/hdb-286/receipt.json` con versiones exactas
(servidor PostgreSQL, `sqlx`) y el resultado positivo/negativo
recortado por AC. Comando directo equivalente:

```sh
HDB286_TEST_DATABASE_URL="postgres://postgres@127.0.0.1:<puerto>/postgres" \
cargo test --offline -p hodei-boards-store --features hosted-postgres \
  --test postgres_external -- --nocapture
```

## Límites declarados

- El proceso `serve-team` (HDB-281) sigue sembrando su registro
  en memoria al arrancar; cablearlo a este journal externo es
  composición posterior (HDB-425). Esta entrega fija la capa de
  datos, el paso operativo de migración, sus tres roles, su TLS y
  su verificación.
- La verificación de hostname exige que el certificado de la
  instancia nombre el host de la URL (idealmente el nombre DNS
  interno, no una IP efímera de malla).
- `sslmode=verify-ca` se rechaza a propósito: sin comprobación de
  nombre no hay identidad del servidor.
- `postgres migrate` no admite destino distinto de la versión que
  conoce el binario ni migraciones «down»: la vuelta atrás es
  `pg_dump`/restauración con el binario anterior.
- La detección de deriva se apoya en la versión y los checksums de
  `schema_migrations`; no introspecciona cada columna o índice para
  detectar ediciones manuales que no toquen el historial registrado.
- En loopback, `postgres` admite texto claro para instancias
  efímeras; cualquier host externo exige `verify-full`.
