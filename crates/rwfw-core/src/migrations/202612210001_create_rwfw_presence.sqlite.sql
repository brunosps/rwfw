-- The presence of R25, SQLite's twin of the Postgres table: the times are the text of
-- Sql::time, the UUIDs their text, the boolean an integer.

CREATE TABLE rwfw_presence (
    id          TEXT PRIMARY KEY,
    key         TEXT NOT NULL,
    channels    TEXT NOT NULL,
    instance    TEXT NOT NULL,
    closing     INTEGER NOT NULL DEFAULT 0,
    opened_at   TEXT NOT NULL,
    ends_at     TEXT NOT NULL,
    expires_at  TEXT NOT NULL
);

CREATE INDEX rwfw_presence_key ON rwfw_presence (key);
CREATE INDEX rwfw_presence_instance ON rwfw_presence (instance);
