-- The cache, the rate limits and the outbound budgets (R21). The guides are docs/CACHE.md and
-- docs/LIMITS.md; the SQL lives in rwfw_core::{cache, limits, budget}.
--
-- LOGGED tables: an UNLOGGED one is emptied by a crash, a failover and (on Neon) every restart
-- of the compute, and never reaches a replica. The hot writes turn synchronous_commit off in
-- their own statement, so a crash loses only the last of them. No row-level security: the
-- cache keeps the tenant in its key, and the limits and budgets belong to the app.
--
-- Only the primary keys are indexed, and no indexed column changes in an update: the updates
-- stay HOT. COLLATE "C" orders the keys by byte, which the cache's prefix range relies on.

-- The ALTER takes ACCESS EXCLUSIVE on rwfw_jobs: failing after 5s beats stopping the queue
-- behind a long transaction. `migrate` can be run again.
SET LOCAL lock_timeout = '5s';

CREATE TABLE public.rwfw_cache (
    tenant_id   TEXT COLLATE "C" NOT NULL DEFAULT '',
    key         TEXT COLLATE "C" NOT NULL,
    -- NULL: the tombstone a `forget` leaves, so a load that began before it does not write back.
    value       BYTEA,
    written_at  TIMESTAMPTZ NOT NULL,
    fresh_until TIMESTAMPTZ NOT NULL,
    expires_at  TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (tenant_id, key)
) WITH (fillfactor = 80);

CREATE TABLE public.rwfw_rate_limits (
    name    TEXT COLLATE "C" NOT NULL,
    key     TEXT COLLATE "C" NOT NULL,
    -- GCRA: the theoretical time of the next slot. A row with tat in the past is an absent one.
    tat     TIMESTAMPTZ NOT NULL,
    -- The decision of the last statement, which RETURNING reads.
    allowed BOOLEAN NOT NULL DEFAULT TRUE,
    PRIMARY KEY (name, key)
) WITH (fillfactor = 70);

CREATE TABLE public.rwfw_budgets (
    name         TEXT COLLATE "C" NOT NULL,
    partition    TEXT COLLATE "C" NOT NULL DEFAULT '',
    tat          TIMESTAMPTZ NOT NULL DEFAULT 'epoch',
    allowed      BOOLEAN NOT NULL DEFAULT TRUE,
    paused_until TIMESTAMPTZ,
    pause_reason TEXT,
    probe_until  TIMESTAMPTZ,
    probe_holder UUID,
    failures     INTEGER NOT NULL DEFAULT 0,
    failed_at    TIMESTAMPTZ,
    PRIMARY KEY (name, partition),
    CONSTRAINT rwfw_budgets_pause_reason CHECK (pause_reason IN ('retry_after', 'circuit'))
) WITH (fillfactor = 70);

CREATE TABLE public.rwfw_budget_slots (
    name        TEXT COLLATE "C" NOT NULL,
    partition   TEXT COLLATE "C" NOT NULL DEFAULT '',
    slot        INTEGER NOT NULL,
    holder      UUID,
    lease_until TIMESTAMPTZ NOT NULL DEFAULT 'epoch',
    PRIMARY KEY (name, partition, slot)
) WITH (fillfactor = 70);

CREATE TABLE public.rwfw_budget_spend (
    name         TEXT COLLATE "C" NOT NULL,
    partition    TEXT COLLATE "C" NOT NULL DEFAULT '',
    -- The day, or the first day of the month, in the budget's time zone.
    period_start DATE NOT NULL,
    spent        BIGINT NOT NULL DEFAULT 0,
    reserved     BIGINT NOT NULL DEFAULT 0,
    -- The limit of the last reservation, for the commands.
    cap          BIGINT NOT NULL,
    PRIMARY KEY (name, partition, period_start),
    CONSTRAINT rwfw_budget_spend_spent CHECK (spent >= 0),
    CONSTRAINT rwfw_budget_spend_reserved CHECK (reserved >= 0)
);

CREATE TABLE public.rwfw_budget_reservations (
    id           UUID PRIMARY KEY,
    name         TEXT COLLATE "C" NOT NULL,
    partition    TEXT COLLATE "C" NOT NULL DEFAULT '',
    period_start DATE NOT NULL,
    amount       BIGINT NOT NULL,
    expires_at   TIMESTAMPTZ NOT NULL
);
CREATE INDEX rwfw_budget_reservations_due
    ON public.rwfw_budget_reservations (name, partition, expires_at);

-- How many times a job waited for a budget or a rate limit, which spends no attempt and no
-- snooze. Written by the worker's wait alone, never by the enqueue: a new binary on the old
-- schema fails only when a job waits.
ALTER TABLE public.rwfw_jobs ADD COLUMN waits INTEGER NOT NULL DEFAULT 0;
