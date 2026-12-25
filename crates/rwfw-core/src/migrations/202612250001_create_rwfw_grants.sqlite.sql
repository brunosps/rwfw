-- The guests of R34, SQLite's twin: the UUIDs are the driver's 16-byte blobs and the times the
-- text of Sql::time.

CREATE TABLE rwfw_grants (
    id             BLOB PRIMARY KEY NOT NULL,
    tenant_id      TEXT NOT NULL DEFAULT '',
    resource_kind  TEXT NOT NULL,
    resource_id    TEXT NOT NULL,
    role           TEXT NOT NULL,
    email          TEXT NOT NULL,
    email_key      TEXT NOT NULL,
    name           TEXT,
    locale         TEXT,
    user_id        BLOB,
    invited_by     BLOB,
    title          TEXT NOT NULL,
    opens          TEXT NOT NULL,
    context        TEXT,
    expires_at     TEXT NOT NULL,
    revoked_at     TEXT,
    created_at     TEXT NOT NULL
);

CREATE UNIQUE INDEX rwfw_grants_one ON rwfw_grants
    (tenant_id, resource_kind, resource_id, email_key) WHERE revoked_at IS NULL;
CREATE INDEX rwfw_grants_user ON rwfw_grants (user_id) WHERE user_id IS NOT NULL;

CREATE TABLE rwfw_grant_links (
    token_hash     TEXT PRIMARY KEY NOT NULL,
    grant_id       BLOB,
    mailbox        TEXT NOT NULL,
    invited_by     BLOB,
    expires_at     TEXT NOT NULL,
    used_at        TEXT,
    created_at     TEXT NOT NULL
);

CREATE INDEX rwfw_grant_links_grant ON rwfw_grant_links (grant_id);
CREATE INDEX rwfw_grant_links_mailbox ON rwfw_grant_links (mailbox, created_at);
CREATE INDEX rwfw_grant_links_inviter ON rwfw_grant_links (invited_by, created_at)
    WHERE invited_by IS NOT NULL;

CREATE TABLE rwfw_guest_sessions (
    token_hash     TEXT NOT NULL,
    grant_id       BLOB NOT NULL,
    expires_at     TEXT NOT NULL,
    created_at     TEXT NOT NULL,
    PRIMARY KEY (token_hash, grant_id)
);

CREATE INDEX rwfw_guest_sessions_grant ON rwfw_guest_sessions (grant_id);
