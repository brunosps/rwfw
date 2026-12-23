-- The flash a page showed (R37), SQLite's twin: one ADD COLUMN a statement.
ALTER TABLE rwfw_flash ADD COLUMN shown_key TEXT;
ALTER TABLE rwfw_flash ADD COLUMN shown_session TEXT;
ALTER TABLE rwfw_flash ADD COLUMN shown_at TEXT;
CREATE INDEX rwfw_flash_shown_key ON rwfw_flash (shown_key) WHERE shown_key IS NOT NULL;
