-- Row-level security by tenant (R17): the functions the policies read, and the ones that
-- protect a table. A transaction gets its scope from `Scope` (rwfw_core::scope), as settings
-- local to it: rwfw.tenant_id, rwfw.user_id and the app's app.* keys. The guide is
-- docs/TENANCY.md.
--
-- The functions live in `public` with the `rwfw_` prefix, not in a schema of their own: a
-- schema named like the login (`rwfw` in development) would take the app's tables through the
-- default search_path, "$user", public.
--
-- Row-level security goes on without FORCE: the owner of the tables, the login that runs the
-- migrations, sees every row, and the app acts as `database.runtime_role`, which owns nothing.
-- A transaction of Scope::unscoped(..) acts as the role rwfw_unscoped_role() names, which one
-- policy on each protected table lets see every row. That policy names the role, so the
-- other roles' queries meet the tenant's policy alone, and an index on its column serves.

-- The role of Scope::unscoped: the login that ran this migration, with `_unscoped`, so two apps
-- on one server, each with its own login, do not share it.
DO $$
BEGIN
    EXECUTE format(
        'CREATE OR REPLACE FUNCTION public.rwfw_unscoped_role() RETURNS name '
        'LANGUAGE sql IMMUTABLE PARALLEL SAFE AS %L',
        format('SELECT %L::name', left(current_user, 54) || '_unscoped'));
END
$$;

-- After the transaction that set it, a setting reads '' on the same connection: nullif makes
-- that NULL, which matches no row.
CREATE OR REPLACE FUNCTION public.rwfw_tenant_id() RETURNS text
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT nullif(current_setting('rwfw.tenant_id', true), '') $$;

CREATE OR REPLACE FUNCTION public.rwfw_user_id() RETURNS text
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT nullif(current_setting('rwfw.user_id', true), '') $$;

-- One of the app's keys: rwfw_setting('app.condominio').
CREATE OR REPLACE FUNCTION public.rwfw_setting(name text) RETURNS text
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT nullif(current_setting(name, true), '') $$;

-- Row-level security on, the policy rwfw_unscoped (every row, to the role of Scope::unscoped,
-- made here when missing) and that role's grants on the table. The app writes its own policies
-- for everyone else. Runs again without error.
CREATE OR REPLACE FUNCTION public.rwfw_enable(target regclass) RETURNS void
    LANGUAGE plpgsql
    AS $$
DECLARE
    unscoped name := public.rwfw_unscoped_role();
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = unscoped) THEN
        BEGIN
            EXECUTE format('CREATE ROLE %I NOLOGIN NOINHERIT', unscoped);
        EXCEPTION
            WHEN duplicate_object OR unique_violation THEN
                NULL; -- another migration made it at the same time
            WHEN insufficient_privilege THEN
                RAISE EXCEPTION 'rwfw_enable: role % does not exist and % cannot create it; run '
                    'as a database admin: CREATE ROLE % NOLOGIN NOINHERIT; GRANT % TO % WITH '
                    'ADMIN OPTION;', unscoped, current_user, unscoped, unscoped, current_user;
        END;
    END IF;
    EXECUTE format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY', target);
    EXECUTE format('DROP POLICY IF EXISTS rwfw_unscoped ON %s', target);
    EXECUTE format(
        'CREATE POLICY rwfw_unscoped ON %s TO %I USING (true) WITH CHECK (true)',
        target, unscoped);
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %s TO %I', target, unscoped);
END
$$;

-- rwfw_enable, and the policy rwfw_tenant: a row is the scope's when `tenant_column` is the
-- scope's tenant. The cast goes on the function's side, so an index on the column still serves.
CREATE OR REPLACE FUNCTION public.rwfw_protect(target regclass, tenant_column name)
    RETURNS void
    LANGUAGE plpgsql
    AS $$
DECLARE
    column_type text;
BEGIN
    SELECT format_type(a.atttypid, a.atttypmod) INTO column_type
    FROM pg_attribute a
    WHERE a.attrelid = target AND a.attname = tenant_column
      AND a.attnum > 0 AND NOT a.attisdropped;
    IF column_type IS NULL THEN
        RAISE EXCEPTION 'rwfw_protect: table % has no column %', target, tenant_column;
    END IF;
    PERFORM public.rwfw_enable(target);
    EXECUTE format('DROP POLICY IF EXISTS rwfw_tenant ON %s', target);
    EXECUTE format(
        'CREATE POLICY rwfw_tenant ON %s USING (%I = public.rwfw_tenant_id()::%s) '
        'WITH CHECK (%I = public.rwfw_tenant_id()::%s)',
        target, tenant_column, column_type, tenant_column, column_type);
END
$$;

-- For the down of a migration: row-level security off, and rwfw's two policies gone. The app
-- drops its own policies first, or the boot refuses a table with policies and no RLS.
CREATE OR REPLACE FUNCTION public.rwfw_unprotect(target regclass) RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    EXECUTE format('DROP POLICY IF EXISTS rwfw_tenant ON %s', target);
    EXECUTE format('DROP POLICY IF EXISTS rwfw_unscoped ON %s', target);
    EXECUTE format('ALTER TABLE %s NO FORCE ROW LEVEL SECURITY', target);
    EXECUTE format('ALTER TABLE %s DISABLE ROW LEVEL SECURITY', target);
END
$$;
