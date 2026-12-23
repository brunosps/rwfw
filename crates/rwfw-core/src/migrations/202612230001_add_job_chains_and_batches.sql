-- Chains and batches of jobs (R28). The guide is docs/JOBS.md, "Chains" and "Batches"; the SQL
-- lives in rwfw_core::jobs::driver and rwfw_core::jobs::group.
--
-- A chain is a column: the steps still to run, prepared when the chain was made, ride on the job
-- that runs now, and its completion inserts the next one. A batch is a row of counters that each
-- member settles once, in the transaction of its last transition (`batch_counted`: the member owes
-- the batch nothing more).
--
-- No row-level security on rwfw_job_batches: like rwfw_jobs it serves the whole app, and the
-- framework filters by tenant. Only the primary key is indexed and the fill factor leaves room, so
-- the one update per member stays HOT.

-- The ALTER takes ACCESS EXCLUSIVE on rwfw_jobs: failing after 5s beats stopping the queue
-- behind a long transaction. `migrate` can be run again.
SET LOCAL lock_timeout = '5s';

ALTER TABLE public.rwfw_jobs ADD COLUMN chain JSONB, ADD COLUMN batch_id TEXT,
    ADD COLUMN batch_counted BOOLEAN NOT NULL DEFAULT FALSE;

-- The members of a batch, for `jobs batch <id>` and the cancel.
CREATE INDEX rwfw_jobs_batch ON public.rwfw_jobs (batch_id, state) WHERE batch_id IS NOT NULL;
-- The members that ended and were not counted: the maintenance sweep's, nearly always empty.
CREATE INDEX rwfw_jobs_batch_unsettled ON public.rwfw_jobs (finished_at)
    WHERE batch_id IS NOT NULL AND NOT batch_counted
      AND state IN ('completed', 'dead', 'cancelled');

CREATE TABLE public.rwfw_job_batches (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    tenant_id    TEXT NOT NULL DEFAULT '',
    user_id      TEXT,
    scope_values JSONB,
    total        BIGINT NOT NULL DEFAULT 0,
    pending      BIGINT NOT NULL DEFAULT 0,
    completed    BIGINT NOT NULL DEFAULT 0,
    failed       BIGINT NOT NULL DEFAULT 0,
    cancelled    BIGINT NOT NULL DEFAULT 0,
    callbacks    JSONB,
    caught_at    TIMESTAMPTZ,
    cancelled_at TIMESTAMPTZ,
    finished_at  TIMESTAMPTZ,
    created_at   TIMESTAMPTZ NOT NULL,
    CONSTRAINT rwfw_job_batches_counts CHECK (pending >= 0 AND total >= 0)
) WITH (fillfactor = 50, autovacuum_vacuum_scale_factor = 0.01, autovacuum_vacuum_threshold = 1000,
        autovacuum_analyze_scale_factor = 0.02);
