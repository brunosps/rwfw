-- The scheduler (R20), SQLite's twin of the Postgres table: times are the text of Sql::time
-- (RFC 3339, milliseconds, +00:00) and args are JSON text.

CREATE TABLE rwfw_schedules (
    name          TEXT PRIMARY KEY,
    job           TEXT NOT NULL,
    args          TEXT NOT NULL,
    definition    TEXT NOT NULL,
    defined_at    TEXT NOT NULL,
    on_missed     TEXT NOT NULL,
    on_overlap    TEXT NOT NULL,
    through       TEXT NOT NULL,
    next_at       TEXT NOT NULL,
    last_at       TEXT,
    last_job_id   INTEGER,
    last_outcome  TEXT,
    last_new_at   TEXT,
    handled_at    TEXT,
    manual_at     TEXT,
    failed_at     TEXT,
    last_error    TEXT,
    missed        INTEGER NOT NULL DEFAULT 0,
    skipped       INTEGER NOT NULL DEFAULT 0,
    streak        INTEGER NOT NULL DEFAULT 0,
    paused_at     TEXT,
    paused_reason TEXT,
    seen_at       TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    CONSTRAINT rwfw_schedules_outcome CHECK (last_outcome IN
        ('enqueued', 'duplicate', 'merged', 'throttled', 'held_by_dead', 'overlap', 'advanced',
         'missed'))
);

ALTER TABLE rwfw_jobs ADD COLUMN schedule TEXT;
ALTER TABLE rwfw_jobs ADD COLUMN scheduled_for TEXT;
ALTER TABLE rwfw_jobs ADD COLUMN retry_wait INTEGER NOT NULL DEFAULT 0;
CREATE INDEX rwfw_jobs_schedule ON rwfw_jobs (schedule, id) WHERE schedule IS NOT NULL;
