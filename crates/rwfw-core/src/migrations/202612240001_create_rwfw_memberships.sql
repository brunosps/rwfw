-- The memberships of R33 (authorization by resource) for an app without a table of its own:
-- `Memberships::framework()` reads and writes it (the guide is docs/AUTH.md). One row says
-- that `user_id` has `role` on the resource `(resource_kind, resource_id)` of the tenant.
--
-- `resource_id` is the id as text, the same form on both backends: a UUID without hyphens and in
-- lower case, an integer in decimal, a string as it is (`AuthzId::canonical`). `tenant_id` is
-- the resource's tenant, `''` for none; every query names it, so the same `resource_id` in two
-- tenants stays apart.
--
-- No row-level security, as the other tables of the core: the framework reads it with the
-- tenant in the query, and the creator of a resource can be given a role before the scope has
-- its tenant.

CREATE TABLE public.rwfw_memberships (
    tenant_id      TEXT NOT NULL DEFAULT '',
    resource_kind  TEXT NOT NULL,
    resource_id    TEXT NOT NULL,
    user_id        UUID NOT NULL,
    role           TEXT NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, resource_kind, resource_id, user_id, role)
);

-- What a user has, for the filter of a list: `user_id = $1 AND resource_kind = $2`.
CREATE INDEX rwfw_memberships_user ON public.rwfw_memberships (user_id, resource_kind);
