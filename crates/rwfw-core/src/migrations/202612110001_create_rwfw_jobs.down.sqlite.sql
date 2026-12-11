-- Without `public.`: on SQLite `DROP TABLE IF EXISTS public.x` passes and drops nothing.
DROP TABLE IF EXISTS rwfw_job_throttles;
DROP TABLE IF EXISTS rwfw_job_queues;
DROP TABLE IF EXISTS rwfw_jobs;
