SET LOCAL lock_timeout = '5s';
ALTER TABLE public.rwfw_jobs DROP COLUMN IF EXISTS trace;
