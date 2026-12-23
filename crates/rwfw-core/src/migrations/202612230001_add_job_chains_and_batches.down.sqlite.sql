-- SQLite does not drop a column an index uses, nor one in an index's predicate: the indexes go
-- first.
DROP TABLE IF EXISTS rwfw_job_batches;
DROP INDEX IF EXISTS rwfw_jobs_batch_unsettled;
DROP INDEX IF EXISTS rwfw_jobs_batch;
ALTER TABLE rwfw_jobs DROP COLUMN batch_counted;
ALTER TABLE rwfw_jobs DROP COLUMN batch_id;
ALTER TABLE rwfw_jobs DROP COLUMN chain;
