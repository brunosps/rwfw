-- The storage of R27. `rwfw_storage_pending` notes every object the framework writes until the
-- app claims it, in the transaction that keeps the reference, and every delete the app asks for,
-- in its transaction; the worker's maintenance deletes what was not claimed and what was asked
-- (the guide is docs/STORAGE.md; the SQL lives in rwfw_core::storage::pending). The times come
-- from the database's clock (`statement_timestamp()`), so the web and the worker compare by the
-- same one. `rwfw_storage_disks` holds the identity of each local disk: every process checks it
-- sees the same folder.
--
-- No row-level security, as the other tables of the core: the framework writes the rows, and
-- the maintenance works across tenants.

CREATE TABLE public.rwfw_storage_pending (
    id            UUID PRIMARY KEY,           -- UUIDv7
    disk          TEXT NOT NULL,
    key           TEXT NOT NULL,              -- of a 'delete_prefix': the prefix, ending in '/'
    kind          TEXT NOT NULL CHECK (kind IN ('put', 'ticket', 'delete', 'delete_prefix')),
    tenant_id     TEXT NOT NULL DEFAULT '',
    user_id       TEXT,                       -- of a ticket
    upload_id     TEXT,                       -- an S3 multipart upload in progress
    byte_size     BIGINT,                     -- of a ticket: the declared size
    content_type  TEXT,                       -- of a ticket
    filename      TEXT,                       -- of a ticket
    cursor        TEXT,                       -- of a 'delete_prefix': the last key deleted
    attempts      INTEGER NOT NULL DEFAULT 0,
    last_error    TEXT,
    created_at    TIMESTAMPTZ NOT NULL,
    expires_at    TIMESTAMPTZ NOT NULL,
    sweeping_at   TIMESTAMPTZ,
    UNIQUE (disk, key)
);

-- The maintenance: what is due.
CREATE INDEX rwfw_storage_pending_expires ON public.rwfw_storage_pending (expires_at);
-- The tickets a user has open.
CREATE INDEX rwfw_storage_pending_tickets ON public.rwfw_storage_pending (user_id)
    WHERE kind = 'ticket';

CREATE TABLE public.rwfw_storage_disks (
    disk        TEXT PRIMARY KEY,
    local_id    UUID NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL
);
