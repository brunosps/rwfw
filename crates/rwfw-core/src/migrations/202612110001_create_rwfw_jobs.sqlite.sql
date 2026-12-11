-- The job queue (R19), SQLite's twin of the Postgres tables: times are the text of
-- Sql::time (RFC 3339, milliseconds, +00:00), args and scope_values are JSON text, booleans
-- are integers. AUTOINCREMENT never reuses an id, so a stale fence never hits a new job.

CREATE TABLE rwfw_jobs (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    name                TEXT NOT NULL,
    queue               TEXT NOT NULL,
    state               TEXT NOT NULL,
    priority            INTEGER NOT NULL DEFAULT 0,
    args                TEXT,
    tenant_id           TEXT NOT NULL DEFAULT '',
    user_id             TEXT,
    scope_values        TEXT,
    unique_key          TEXT,
    unique_mode         TEXT,
    run_at              TEXT NOT NULL,
    run_by              TEXT,
    expires_at          TEXT,
    expire_after_ms     INTEGER,
    attempt             INTEGER NOT NULL DEFAULT 0,
    runs                INTEGER NOT NULL DEFAULT 0,
    releases            INTEGER NOT NULL DEFAULT 0,
    losses              INTEGER NOT NULL DEFAULT 0,
    snoozes             INTEGER NOT NULL DEFAULT 0,
    decode_failures     INTEGER NOT NULL DEFAULT 0,
    max_attempts        INTEGER,
    timeout_ms          INTEGER,
    worker_id           TEXT,
    attempted_at        TEXT,
    lease_until         TEXT,
    cancel_requested_at TEXT,
    sensitive           INTEGER NOT NULL DEFAULT 0,
    last_error          TEXT,
    dead_reason         TEXT,
    created_at          TEXT NOT NULL,
    finished_at         TEXT,
    CONSTRAINT rwfw_jobs_state CHECK (state IN
        ('scheduled', 'available', 'running', 'completed', 'dead', 'cancelled')),
    CONSTRAINT rwfw_jobs_unique_mode CHECK (unique_mode IN ('pending', 'active'))
);

CREATE INDEX rwfw_jobs_claim ON rwfw_jobs (queue, priority DESC, run_at, id)
    WHERE state = 'available';
CREATE INDEX rwfw_jobs_due ON rwfw_jobs (run_at) WHERE state = 'scheduled';
CREATE INDEX rwfw_jobs_due_queue ON rwfw_jobs (queue, run_at) WHERE state = 'scheduled';
CREATE INDEX rwfw_jobs_running ON rwfw_jobs (worker_id, id) WHERE state = 'running';
CREATE INDEX rwfw_jobs_finished ON rwfw_jobs (state, finished_at)
    WHERE state IN ('completed', 'dead', 'cancelled');
CREATE INDEX rwfw_jobs_expiring ON rwfw_jobs (expires_at)
    WHERE expires_at IS NOT NULL AND state IN ('scheduled', 'available');
CREATE UNIQUE INDEX rwfw_jobs_unique_pending ON rwfw_jobs (name, tenant_id, unique_key)
    WHERE unique_mode IS NOT NULL AND state IN ('scheduled', 'available');
CREATE UNIQUE INDEX rwfw_jobs_unique_active ON rwfw_jobs (name, tenant_id, unique_key)
    WHERE unique_mode = 'active' AND state IN ('scheduled', 'available', 'running');
CREATE INDEX rwfw_jobs_dead_key ON rwfw_jobs (name, tenant_id, unique_key, finished_at)
    WHERE unique_key IS NOT NULL AND state = 'dead';

CREATE TABLE rwfw_job_queues (
    name          TEXT PRIMARY KEY,
    paused_at     TEXT,
    paused_reason TEXT,
    worked_at     TEXT,
    worked_by     TEXT,
    waiting       INTEGER,
    sampled_at    TEXT
);

CREATE TABLE rwfw_job_throttles (
    name       TEXT NOT NULL,
    tenant_id  TEXT NOT NULL,
    unique_key TEXT NOT NULL,
    next_at    TEXT NOT NULL,
    PRIMARY KEY (name, tenant_id, unique_key)
);
