-- The trace of a job (R32): the W3C `traceparent` of the request or the job that enqueued it, so
-- the log and the traces join what one request set off. The guide is docs/TRACING.md. NULL for a
-- job of the scheduler, of a command, and of an older version: its attempt starts a trace.

-- The ALTER takes ACCESS EXCLUSIVE on rwfw_jobs for an instant (a nullable column is only
-- catalog): failing after 5s beats stopping the queue behind a long transaction. `migrate` can be
-- run again.
SET LOCAL lock_timeout = '5s';

ALTER TABLE public.rwfw_jobs ADD COLUMN trace TEXT;
