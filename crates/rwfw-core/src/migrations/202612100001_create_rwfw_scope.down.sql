-- The down of create_rwfw_scope: the functions go. A policy that still reads one of them
-- stops it, as it should: the app's migrations that protect tables roll back first. The role of
-- Scope::unscoped belongs to the server, not to this database, and stays.
DROP FUNCTION IF EXISTS public.rwfw_unprotect(regclass);
DROP FUNCTION IF EXISTS public.rwfw_protect(regclass, name);
DROP FUNCTION IF EXISTS public.rwfw_enable(regclass);
DROP FUNCTION IF EXISTS public.rwfw_setting(text);
DROP FUNCTION IF EXISTS public.rwfw_user_id();
DROP FUNCTION IF EXISTS public.rwfw_tenant_id();
DROP FUNCTION IF EXISTS public.rwfw_unscoped_role();
