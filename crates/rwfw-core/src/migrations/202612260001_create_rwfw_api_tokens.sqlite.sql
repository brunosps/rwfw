-- The API tokens of R35, SQLite's twin: the UUIDs are the driver's 16-byte blobs and the times the
-- text of Sql::time.

CREATE TABLE rwfw_api_tokens (
    id                  BLOB PRIMARY KEY NOT NULL,
    tenant_id           TEXT NOT NULL DEFAULT '',
    resource_kind       TEXT NOT NULL,
    resource_id         TEXT NOT NULL,
    role                TEXT NOT NULL,
    name                TEXT NOT NULL,
    user_id             BLOB,
    created_by          BLOB,
    created_at          TEXT NOT NULL,
    expires_at          TEXT NOT NULL,
    last_used_at        TEXT,
    revoked_at          TEXT,
    revoked_by          BLOB,
    revoked_reason      TEXT,
    token_hash          TEXT,
    hint                TEXT NOT NULL,
    secret_at           TEXT NOT NULL,
    secret_by           BLOB,
    secret_mark         TEXT,
    previous_hash       TEXT,
    previous_by         BLOB,
    previous_mark       TEXT,
    previous_expires_at TEXT
);

CREATE UNIQUE INDEX rwfw_api_tokens_hash ON rwfw_api_tokens (token_hash);
CREATE UNIQUE INDEX rwfw_api_tokens_previous ON rwfw_api_tokens (previous_hash);
CREATE UNIQUE INDEX rwfw_api_tokens_name ON rwfw_api_tokens
    (tenant_id, resource_kind, resource_id, COALESCE(user_id, x'00'), lower(name))
    WHERE revoked_at IS NULL;
CREATE INDEX rwfw_api_tokens_user ON rwfw_api_tokens (user_id) WHERE user_id IS NOT NULL;
CREATE INDEX rwfw_api_tokens_created_by ON rwfw_api_tokens (created_by);
CREATE INDEX rwfw_api_tokens_secret_by ON rwfw_api_tokens (secret_by);
CREATE INDEX rwfw_api_tokens_previous_by ON rwfw_api_tokens (previous_by)
    WHERE previous_by IS NOT NULL;
