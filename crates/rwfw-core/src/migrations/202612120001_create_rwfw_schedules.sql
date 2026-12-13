-- The scheduler (R20): one row per schedule, and the schedule a job came from. The guide is
-- docs/SCHEDULE.md. The definition lives in the code; the row keeps its state (`through`, the
-- mark: every time up to it was handled) and a copy of what the last worker declared, for the
-- `schedule:*` commands. The SQL lives in rwfw_core::schedule::driver.
--
-- No row-level security: the scheduler handles the schedules of the whole app, and no row has a
-- tenant. Only the primary key is indexed, so the updates of the mark stay HOT.

-- The ALTER takes ACCESS EXCLUSIVE on rwfw_jobs: failing after 5s beats stopping the queue
-- behind a long transaction. `migrate` can be run again.
SET LOCAL lock_timeout = '5s';

CREATE TABLE public.rwfw_schedules (
    name          TEXT PRIMARY KEY,
    job           TEXT NOT NULL,
    args          JSONB NOT NULL,
    definition    TEXT NOT NULL,
    defined_at    TIMESTAMPTZ NOT NULL,
    on_missed     TEXT NOT NULL,
    on_overlap    TEXT NOT NULL,
    through       TIMESTAMPTZ NOT NULL,
    next_at       TIMESTAMPTZ NOT NULL,
    last_at       TIMESTAMPTZ,
    last_job_id   BIGINT,
    last_outcome  TEXT,
    last_new_at   TIMESTAMPTZ,
    handled_at    TIMESTAMPTZ,
    manual_at     TIMESTAMPTZ,
    failed_at     TIMESTAMPTZ,
    last_error    TEXT,
    missed        BIGINT NOT NULL DEFAULT 0,
    skipped       BIGINT NOT NULL DEFAULT 0,
    streak        INTEGER NOT NULL DEFAULT 0,
    paused_at     TIMESTAMPTZ,
    paused_reason TEXT,
    seen_at       TIMESTAMPTZ NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL,
    CONSTRAINT rwfw_schedules_outcome CHECK (last_outcome IN
        ('enqueued', 'duplicate', 'merged', 'throttled', 'held_by_dead', 'overlap', 'advanced',
         'missed'))
) WITH (fillfactor = 50);

-- retry_wait: the job failed an attempt and waits for its backoff, so a schedule's next time
-- may run it sooner. Never a snooze, nor a job given back while its code may still run.
ALTER TABLE public.rwfw_jobs ADD COLUMN schedule TEXT, ADD COLUMN scheduled_for TIMESTAMPTZ,
    ADD COLUMN retry_wait BOOLEAN NOT NULL DEFAULT FALSE;
CREATE INDEX rwfw_jobs_schedule ON public.rwfw_jobs (schedule, id) WHERE schedule IS NOT NULL;
