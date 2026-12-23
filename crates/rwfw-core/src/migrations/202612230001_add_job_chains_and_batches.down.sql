SET LOCAL lock_timeout = '5s';
DROP TABLE IF EXISTS public.rwfw_job_batches;
DROP INDEX IF EXISTS public.rwfw_jobs_batch_unsettled;
DROP INDEX IF EXISTS public.rwfw_jobs_batch;
ALTER TABLE public.rwfw_jobs DROP COLUMN IF EXISTS batch_counted, DROP COLUMN IF EXISTS batch_id,
    DROP COLUMN IF EXISTS chain;
