-- The storage of R27, SQLite's twin of the Postgres tables: the times are the text of
-- Sql::time, the UUIDs their text with hyphens.

CREATE TABLE rwfw_storage_pending (
    id            TEXT PRIMARY KEY,
    disk          TEXT NOT NULL,
    key           TEXT NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN ('put', 'ticket', 'delete', 'delete_prefix')),
    tenant_id     TEXT NOT NULL DEFAULT '',
    user_id       TEXT,
    upload_id     TEXT,
    byte_size     INTEGER,
    content_type  TEXT,
    filename      TEXT,
    cursor        TEXT,
    attempts      INTEGER NOT NULL DEFAULT 0,
    last_error    TEXT,
    created_at    TEXT NOT NULL,
    expires_at    TEXT NOT NULL,
    sweeping_at   TEXT,
    UNIQUE (disk, key)
);

CREATE INDEX rwfw_storage_pending_expires ON rwfw_storage_pending (expires_at);
CREATE INDEX rwfw_storage_pending_tickets ON rwfw_storage_pending (user_id) WHERE kind = 'ticket';

CREATE TABLE rwfw_storage_disks (
    disk        TEXT PRIMARY KEY,
    local_id    TEXT NOT NULL,
    created_at  TEXT NOT NULL
);
