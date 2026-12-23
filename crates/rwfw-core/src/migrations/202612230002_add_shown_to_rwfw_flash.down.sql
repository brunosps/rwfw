SET LOCAL lock_timeout = '5s';
DROP INDEX IF EXISTS rwfw_flash_shown_key;
ALTER TABLE rwfw_flash DROP COLUMN IF EXISTS shown_at, DROP COLUMN IF EXISTS shown_session,
    DROP COLUMN IF EXISTS shown_key;
