-- The steps of a job (R29): what `ctx.step` and `ctx.sleep_until` recorded, in order, as a JSON
-- list of {name, at, value} or {name, at, until}. The guide is docs/JOBS.md, "Steps". NULL for a
-- job without steps.

-- The ALTER takes ACCESS EXCLUSIVE on rwfw_jobs for an instant (a nullable column is only
-- catalog): failing after 5s beats stopping the queue behind a long transaction. `migrate` can be
-- run again.
SET LOCAL lock_timeout = '5s';

ALTER TABLE public.rwfw_jobs ADD COLUMN steps JSONB;
