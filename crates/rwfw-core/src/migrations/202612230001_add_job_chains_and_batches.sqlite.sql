-- Chains and batches of jobs (R28), SQLite's twin of the Postgres migration: times are the text
-- of Sql::time (RFC 3339, milliseconds, +00:00), JSON is text and booleans are 0 and 1.

ALTER TABLE rwfw_jobs ADD COLUMN chain TEXT;
ALTER TABLE rwfw_jobs ADD COLUMN batch_id TEXT;
ALTER TABLE rwfw_jobs ADD COLUMN batch_counted INTEGER NOT NULL DEFAULT 0;

CREATE INDEX rwfw_jobs_batch ON rwfw_jobs (batch_id, state) WHERE batch_id IS NOT NULL;
CREATE INDEX rwfw_jobs_batch_unsettled ON rwfw_jobs (finished_at)
    WHERE batch_id IS NOT NULL AND batch_counted = 0
      AND state IN ('completed', 'dead', 'cancelled');

CREATE TABLE rwfw_job_batches (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    tenant_id    TEXT NOT NULL DEFAULT '',
    user_id      TEXT,
    scope_values TEXT,
    total        INTEGER NOT NULL DEFAULT 0,
    pending      INTEGER NOT NULL DEFAULT 0,
    completed    INTEGER NOT NULL DEFAULT 0,
    failed       INTEGER NOT NULL DEFAULT 0,
    cancelled    INTEGER NOT NULL DEFAULT 0,
    callbacks    TEXT,
    caught_at    TEXT,
    cancelled_at TEXT,
    finished_at  TEXT,
    created_at   TEXT NOT NULL,
    CONSTRAINT rwfw_job_batches_counts CHECK (pending >= 0 AND total >= 0)
);
