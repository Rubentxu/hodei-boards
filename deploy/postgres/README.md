# PostgreSQL externo del perfil alojado (HDB-286 / KUBE-20)

Esta guía declara qué reside en Git o en ficheros y qué en el
journal/PostgreSQL, y cómo se opera la instancia externa: TLS
verificado, migrador exclusivo, roles separados, versionado de
esquema y comportamiento ante fallos. La implementación vive en
`crates/hodei-boards-store` (feature `hosted-postgres`, módulos
`postgres::migrate` y `postgres::connection`).

## Qué reside dónde

| Dato | Residencia | Autoridad |
|---|---|---|
| Tareas, documentos y decisiones del backlog | Markdown en el árbol Git del proyecto | Git (el journal nunca confirma una mutación canónica por sí solo) |
| Estado operativo local (perfil local) | SQLite en `.hodei-boards/operational-state`, fuera del árbol canónico | Fichero local; no es autoridad cruzada |
| Journal de operaciones (preparación, confirmación, payloads conservados, receipts) | PostgreSQL: `operations`, `operational_receipts` | PostgreSQL (perfil alojado) |
| Coordinación de escritor único | PostgreSQL: `writer_leases` (generaciones con fencing `SELECT ... FOR UPDATE`) | PostgreSQL |
| Cabezas confirmadas y proyecciones reconstruibles | PostgreSQL: `confirmed_heads`, `projection_heads`, `projection_entries` | PostgreSQL (derivadas; se reconstruyen desde el journal) |
| Outbox de auditoría | PostgreSQL: `audit_outbox` | PostgreSQL (deduplicado por identidad) |
| Versión de esquema y checksums | PostgreSQL: `schema_migrations` | PostgreSQL (escrita solo por el migrador) |
| Registro de equipo del proceso `serve-team` (proyectos/fuentes/vistas por cuenta) | Memoria del proceso, sembrada desde la configuración al arrancar | Volátil por diseño declarado en HDB-281; su persistencia externa es trabajo posterior y no se disimula aquí |
| Secretos (contraseñas, certificados, tokens) | Solo en el despliegue (variables de entorno / almacén de secretos) | Nunca en Git ni en el journal |

Regla de oro: Git manda en el contenido canónico; el journal
registra intenciones y resultados observados y se reconcilia
contra el árbol, sin atomicidad Git+SQL fingida. Borrar el
journal no borra tareas; reconstruir proyecciones no repite
ejecuciones (la deduplicación por identidad se conserva).

## Roles separados

Dos roles de login, sin superuser:

- `hodei_migrator`: único con `CREATE` sobre el esquema. Ejecuta
  las migraciones versionadas (DDL + fila en `schema_migrations`,
  en la misma transacción) bajo lock advisory exclusivo.
- `hodei_runtime`: `SELECT/INSERT/UPDATE/DELETE` sobre las tablas
  del journal y `USAGE` sobre sus secuencias. Sin `CREATE` en el
  esquema: el servidor rechaza su DDL (SQLSTATE 42501).

Alta y grants: [`roles.sql`](roles.sql), ejecutado como
superusuario con las contraseñas por variable de psql. Orden:
roles → migrar con el rol migrador → grants DML (el script ya los
incluye y los privilegios por defecto cubren migraciones futuras;
re-ejecutarlo tras migrar es seguro).

La separación se hace cumplir también en código: la apertura en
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
- El migrador toma `pg_advisory_lock` de sesión: un solo proceso
  ejecuta DDL a la vez; los demás esperan. Cada migración confirma
  su DDL y su fila de versión en una sola transacción: una
  migración interrumpida no deja fila, y el runtime sigue
  rechazando escrituras.
- Los checksums aplicados se verifican en cada ejecución de
  migración y en cada probe de readiness. Una divergencia (código
  distinto o edición manual) rechaza migrar y escribir.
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

`PgOperationStore::check_ready` resume el estado del esquema:
`Ready` (versión correcta, checksums válidos, sin migración en
curso), `Migrating`, `SchemaBehind { found, expected }`,
`SchemaCorrupt` o `Unreachable`. Un único escritor de DDL y el
lease de escritor del journal son las dos únicas vías de escritura
concurrente, y ambas están serializadas (lock advisory y
`SELECT ... FOR UPDATE` con generación).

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
  -d "$ADMIN_DATABASE_URL" -f deploy/postgres/roles.sql

# 2. Migrar (rol migrador, TLS verificado; proceso único/one-shot)
#    PgOperationStore::connect_migrator_tls(&migrator_url)

# 3. Servir (rol runtime, TLS verificado; sin DDL jamás)
#    PgOperationStore::connect_runtime_tls(&runtime_url)
```

## Evidencia reproducible

```sh
python3 compat/runner/hdb286_receipt.py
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
  composición posterior. Esta entrega fija la capa de datos, sus
  roles, su TLS y su verificación.
- La verificación de hostname exige que el certificado de la
  instancia nombre el host de la URL (idealmente el nombre DNS
  interno, no una IP efímera de malla).
- `sslmode=verify-ca` se rechaza a propósito: sin comprobación de
  nombre no hay identidad del servidor.
