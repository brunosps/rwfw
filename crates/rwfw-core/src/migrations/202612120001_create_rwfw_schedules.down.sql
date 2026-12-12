SET LOCAL lock_timeout = '5s';
DROP INDEX IF EXISTS public.rwfw_jobs_schedule;
ALTER TABLE public.rwfw_jobs DROP COLUMN IF EXISTS schedule, DROP COLUMN IF EXISTS scheduled_for,
    DROP COLUMN IF EXISTS retry_wait;
DROP TABLE IF EXISTS public.rwfw_schedules;
