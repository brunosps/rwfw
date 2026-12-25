-- The guests of R34 (the guide is docs/AUTH.md): whoever has no account and opens one thing by a
-- link in an email. Three tables, because they are three deadlines:
--
-- - `rwfw_grants`: who (the email), what (the resource and the role) and until when. At most one
--   that is not revoked for a resource and an email: inviting again keeps the row.
-- - `rwfw_grant_links`: the links mailed, one use each. Only the SHA-256 of the token is kept.
-- - `rwfw_guest_sessions`: what a browser opened, by the SHA-256 of its cookie; a cookie has one
--   row for each grant.
--
-- `resource_id` and `tenant_id` are as in `rwfw_memberships`. No row-level security either: the
-- framework reads them before the scope has a tenant, and every check compares the tenant.

CREATE TABLE public.rwfw_grants (
    id             UUID PRIMARY KEY,
    tenant_id      TEXT NOT NULL DEFAULT '',
    resource_kind  TEXT NOT NULL,
    resource_id    TEXT NOT NULL,
    role           TEXT NOT NULL,
    email          TEXT NOT NULL,
    email_key      TEXT NOT NULL,
    name           TEXT,
    locale         TEXT,
    -- The account behind the grant, for an account limited to one resource.
    user_id        UUID,
    -- Who invited: an account, or NULL for the app itself.
    invited_by     UUID,
    title          TEXT NOT NULL,
    opens          TEXT NOT NULL,
    -- What the app gave for the mail, as JSON, to send it again.
    context        TEXT,
    expires_at     TIMESTAMPTZ NOT NULL,
    revoked_at     TIMESTAMPTZ,
    created_at     TIMESTAMPTZ NOT NULL
);

CREATE UNIQUE INDEX rwfw_grants_one ON public.rwfw_grants
    (tenant_id, resource_kind, resource_id, email_key) WHERE revoked_at IS NULL;
CREATE INDEX rwfw_grants_user ON public.rwfw_grants (user_id) WHERE user_id IS NOT NULL;

CREATE TABLE public.rwfw_grant_links (
    token_hash     TEXT PRIMARY KEY,
    -- NULL once the grant was deleted: the row stays a day, for the limits.
    grant_id       UUID,
    -- The keyed digest of the email, for the limit of a mailbox.
    mailbox        TEXT NOT NULL,
    invited_by     UUID,
    expires_at     TIMESTAMPTZ NOT NULL,
    used_at        TIMESTAMPTZ,
    created_at     TIMESTAMPTZ NOT NULL
);

CREATE INDEX rwfw_grant_links_grant ON public.rwfw_grant_links (grant_id);
CREATE INDEX rwfw_grant_links_mailbox ON public.rwfw_grant_links (mailbox, created_at);
CREATE INDEX rwfw_grant_links_inviter ON public.rwfw_grant_links (invited_by, created_at)
    WHERE invited_by IS NOT NULL;

CREATE TABLE public.rwfw_guest_sessions (
    token_hash     TEXT NOT NULL,
    grant_id       UUID NOT NULL,
    expires_at     TIMESTAMPTZ NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (token_hash, grant_id)
);

CREATE INDEX rwfw_guest_sessions_grant ON public.rwfw_guest_sessions (grant_id);
