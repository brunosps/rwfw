-- The trace of a job (R32), SQLite's twin of the Postgres migration.
ALTER TABLE rwfw_jobs ADD COLUMN trace TEXT;
