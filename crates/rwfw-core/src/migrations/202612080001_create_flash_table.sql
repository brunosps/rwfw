CREATE TABLE IF NOT EXISTS rwfw_flash (
    id TEXT PRIMARY KEY NOT NULL,
    data TEXT NOT NULL,
    expires_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS rwfw_flash_expires_at ON rwfw_flash (expires_at);
