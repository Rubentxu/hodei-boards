-- Roles separados para el PostgreSQL externo (HDB-286 / HDB-426).
--
-- Tres identidades sin superuser: migracion (DDL), aplicacion (DML
-- sin DDL) y observacion (solo lectura). Ejecutar como superusuario
-- contra la base de despliegue, con las contraseñas en variables de
-- psql (nunca en el repo ni en argumentos de proceso):
--
--   psql -X -v ON_ERROR_STOP=1 \
--     -v hb_db=hodei_boards \
--     -v hb_migrator_password="$HODEI_PG_MIGRATOR_PASSWORD" \
--     -v hb_runtime_password="$HODEI_PG_RUNTIME_PASSWORD" \
--     -v hb_observer_password="$HODEI_PG_OBSERVER_PASSWORD" \
--     -d "$ADMIN_DATABASE_URL" -f deploy/postgres/roles.sql
--
-- Orden operativo: crear roles (este script, re-ejecutable) ->
-- migrar esquema con el rol migrador (hodei-boards postgres migrate)
-- -> servir la aplicacion con el rol runtime (postgres ready) y
-- observar con el rol observer (postgres plan/observe). Los grants
-- DML y SELECT cubren las tablas ya creadas y, por privilegios por
-- defecto, las que cree el migrador en migraciones futuras.
-- Excepcion: schema_migrations es solo lectura para runtime y
-- observer; su DML se revoca explicitamente mas abajo y el paso de
-- migracion repite la revocacion al crear la tabla.

-- Rol migrador: único autorizado a ejecutar DDL (migraciones).
DO $$
BEGIN
    CREATE ROLE hodei_migrator LOGIN
        NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;
EXCEPTION WHEN duplicate_object THEN NULL;
END
$$;

-- Rol runtime (identidad de aplicacion): DML del journal, sin
-- privilegios de migracion ni DDL y sin DML sobre schema_migrations.
DO $$
BEGIN
    CREATE ROLE hodei_runtime LOGIN
        NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;
EXCEPTION WHEN duplicate_object THEN NULL;
END
$$;

-- Rol observador: solo lectura para plan y readiness; sin DDL ni DML.
DO $$
BEGIN
    CREATE ROLE hodei_observer LOGIN
        NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;
EXCEPTION WHEN duplicate_object THEN NULL;
END
$$;

ALTER ROLE hodei_migrator WITH LOGIN PASSWORD :'hb_migrator_password'
    NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;
ALTER ROLE hodei_runtime WITH LOGIN PASSWORD :'hb_runtime_password'
    NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;
ALTER ROLE hodei_observer WITH LOGIN PASSWORD :'hb_observer_password'
    NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;

GRANT CONNECT ON DATABASE :"hb_db" TO hodei_migrator, hodei_runtime, hodei_observer;

-- El migrador crea objetos en el esquema; runtime y observador solo
-- los usan (ninguno recibe CREATE, asi que el servidor rechaza su DDL).
GRANT USAGE, CREATE ON SCHEMA public TO hodei_migrator;
GRANT USAGE ON SCHEMA public TO hodei_runtime, hodei_observer;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;

-- DML del runtime sobre el journal existente...
GRANT SELECT, INSERT, UPDATE, DELETE
    ON ALL TABLES IN SCHEMA public TO hodei_runtime;
GRANT USAGE, SELECT
    ON ALL SEQUENCES IN SCHEMA public TO hodei_runtime;

-- ...y sobre lo que el migrador cree después (migraciones futuras).
ALTER DEFAULT PRIVILEGES FOR ROLE hodei_migrator IN SCHEMA public
    GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO hodei_runtime;
ALTER DEFAULT PRIVILEGES FOR ROLE hodei_migrator IN SCHEMA public
    GRANT USAGE, SELECT ON SEQUENCES TO hodei_runtime;

-- Observacion: solo SELECT sobre lo existente y sobre lo que cree el
-- migrador después. No concede DDL ni DML.
GRANT SELECT
    ON ALL TABLES IN SCHEMA public TO hodei_observer;
ALTER DEFAULT PRIVILEGES FOR ROLE hodei_migrator IN SCHEMA public
    GRANT SELECT ON TABLES TO hodei_observer;

-- El historial de esquema solo lo escribe el migrador. Los
-- privilegios por defecto conceden DML al runtime sobre tablas
-- nuevas, incluida schema_migrations, asi que se revoca de forma
-- explicita cuando la tabla ya existe; el paso de migracion repite
-- la revocacion al crearla. El runtime conserva SELECT y el
-- observador mantiene solo SELECT.
DO $$
BEGIN
    IF to_regclass('public.schema_migrations') IS NOT NULL THEN
        REVOKE INSERT, UPDATE, DELETE, TRUNCATE
            ON TABLE public.schema_migrations FROM hodei_runtime;
    END IF;
END
$$;
