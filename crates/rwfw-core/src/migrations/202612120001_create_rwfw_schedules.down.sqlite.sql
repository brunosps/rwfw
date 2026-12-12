-- SQLite does not drop an indexed column: the index goes first.
DROP INDEX IF EXISTS rwfw_jobs_schedule;
ALTER TABLE rwfw_jobs DROP COLUMN retry_wait;
ALTER TABLE rwfw_jobs DROP COLUMN scheduled_for;
ALTER TABLE rwfw_jobs DROP COLUMN schedule;
DROP TABLE IF EXISTS rwfw_schedules;
