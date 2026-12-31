-- The steps of a job (R29), SQLite's twin of the Postgres migration.
ALTER TABLE rwfw_jobs ADD COLUMN steps TEXT;
