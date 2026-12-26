-- The API tokens of R35 (the guide is docs/API_TOKENS.md): one row for each, which is never
-- deleted, since the app's own tables point to it. Only the SHA-256 of a value is kept.
--
-- An app may read it by SQL, joined by the id; the two hashes are not part of that contract, and
-- only rwfw writes here. `resource_id` and `tenant_id` are as in `rwfw_memberships`. No row-level
-- security: a request's token is read before the scope has a tenant.

CREATE TABLE public.rwfw_api_tokens (
    id                  UUID PRIMARY KEY,
    tenant_id           TEXT NOT NULL DEFAULT '',
    resource_kind       TEXT NOT NULL,
    resource_id         TEXT NOT NULL,
    role                TEXT NOT NULL,
    name                TEXT NOT NULL,
    -- The owner of a personal token; NULL for one of the resource.
    user_id             UUID,
    created_by          UUID,
    created_at          TIMESTAMPTZ NOT NULL,
    expires_at          TIMESTAMPTZ NOT NULL,
    last_used_at        TIMESTAMPTZ,
    revoked_at          TIMESTAMPTZ,
    revoked_by          UUID,
    revoked_reason      TEXT,
    -- NULL once revoked.
    token_hash          TEXT,
    -- What a page shows of the value: `cs_k3f7`.
    hint                TEXT NOT NULL,
    secret_at           TIMESTAMPTZ NOT NULL,
    -- Who saw the value, and a copy of their `credentials_changed_at` of then: once the two
    -- differ, a personal token stops and the resource's asks for a review.
    secret_by           UUID,
    secret_mark         TIMESTAMPTZ,
    -- The value before the last rotation, while it still counts.
    previous_hash       TEXT,
    previous_by         UUID,
    previous_mark       TIMESTAMPTZ,
    previous_expires_at TIMESTAMPTZ
);

-- Partial, so that Postgres does not take the two hashes as a key of the row: a revocation, which
-- clears them, would wait for every request that wrote a row with a foreign key to it.
CREATE UNIQUE INDEX rwfw_api_tokens_hash ON public.rwfw_api_tokens (token_hash)
    WHERE token_hash IS NOT NULL;
CREATE UNIQUE INDEX rwfw_api_tokens_previous ON public.rwfw_api_tokens (previous_hash)
    WHERE previous_hash IS NOT NULL;
CREATE UNIQUE INDEX rwfw_api_tokens_name ON public.rwfw_api_tokens
    (tenant_id, resource_kind, resource_id,
     COALESCE(user_id, '00000000-0000-0000-0000-000000000000'::uuid), lower(name))
    WHERE revoked_at IS NULL;
CREATE INDEX rwfw_api_tokens_user ON public.rwfw_api_tokens (user_id) WHERE user_id IS NOT NULL;
CREATE INDEX rwfw_api_tokens_created_by ON public.rwfw_api_tokens (created_by);
CREATE INDEX rwfw_api_tokens_secret_by ON public.rwfw_api_tokens (secret_by);
CREATE INDEX rwfw_api_tokens_previous_by ON public.rwfw_api_tokens (previous_by)
    WHERE previous_by IS NOT NULL;
