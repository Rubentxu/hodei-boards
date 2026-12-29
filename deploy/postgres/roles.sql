-- Roles separados para el PostgreSQL externo (HDB-286 / KUBE-20).
--
-- Ejecutar como superusuario contra la base de despliegue, con las
-- contraseñas en variables de psql (nunca en el repo):
--
--   psql -X -v ON_ERROR_STOP=1 \
--     -v hb_db=hodei_boards \
--     -v hb_migrator_password="$HODEI_PG_MIGRATOR_PASSWORD" \
--     -v hb_runtime_password="$HODEI_PG_RUNTIME_PASSWORD" \
--     -d "$ADMIN_DATABASE_URL" -f deploy/postgres/roles.sql
--
-- Orden operativo: crear roles (este script) -> migrar esquema con
-- el rol migrador (connect_migrator_tls) -> conceder DML al rol
-- runtime sobre las tablas ya creadas y para las futuras
-- (secciones finales de este script; re-ejecutable tras migrar).

-- Rol migrador: único autorizado a ejecutar DDL (migraciones).
DO $$
BEGIN
    CREATE ROLE hodei_migrator LOGIN
        NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;
EXCEPTION WHEN duplicate_object THEN NULL;
END
$$;

-- Rol runtime: DML del journal, sin privilegios de migración.
DO $$
BEGIN
    CREATE ROLE hodei_runtime LOGIN
        NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;
EXCEPTION WHEN duplicate_object THEN NULL;
END
$$;

ALTER ROLE hodei_migrator WITH LOGIN PASSWORD :'hb_migrator_password'
    NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;
ALTER ROLE hodei_runtime WITH LOGIN PASSWORD :'hb_runtime_password'
    NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;

GRANT CONNECT ON DATABASE :"hb_db" TO hodei_migrator, hodei_runtime;

-- El migrador crea objetos en el esquema; el runtime solo los usa.
GRANT USAGE, CREATE ON SCHEMA public TO hodei_migrator;
GRANT USAGE ON SCHEMA public TO hodei_runtime;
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
