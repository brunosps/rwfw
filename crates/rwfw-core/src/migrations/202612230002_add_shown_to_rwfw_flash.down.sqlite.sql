-- SQLite does not drop an indexed column: the index goes first.
DROP INDEX IF EXISTS rwfw_flash_shown_key;
ALTER TABLE rwfw_flash DROP COLUMN shown_at;
ALTER TABLE rwfw_flash DROP COLUMN shown_session;
ALTER TABLE rwfw_flash DROP COLUMN shown_key;
