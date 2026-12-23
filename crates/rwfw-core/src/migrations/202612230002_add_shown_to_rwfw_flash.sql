-- The flash a page showed (R37): the row stays, bound to that render by `shown_key` (the hash of
-- a key the page's <rwfw-stream> carries) and to the session, so the refresh of a live page shows
-- it again until `expires_at`. The guide is docs/STREAMS.md. Times are ISO text, as in the rest of
-- the table.

-- Every page with the cookie reads rwfw_flash: failing after 5s beats holding them up behind a
-- long transaction. `migrate` can be run again.
SET LOCAL lock_timeout = '5s';

ALTER TABLE rwfw_flash ADD COLUMN shown_key TEXT, ADD COLUMN shown_session TEXT,
    ADD COLUMN shown_at TEXT;
CREATE INDEX rwfw_flash_shown_key ON rwfw_flash (shown_key) WHERE shown_key IS NOT NULL;
