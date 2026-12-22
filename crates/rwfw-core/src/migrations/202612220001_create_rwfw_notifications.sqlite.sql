-- The notifications of R26, SQLite's twin of the Postgres tables: the times are the text of
-- Sql::time, the UUIDs their text with hyphens, the JSON text and the boolean an integer.

CREATE TABLE rwfw_notifications (
    id            TEXT PRIMARY KEY,
    delivery_id   TEXT NOT NULL,
    user_id       TEXT NOT NULL,
    tenant_id     TEXT NOT NULL DEFAULT '',
    notification  TEXT NOT NULL,
    title         TEXT NOT NULL,
    body          TEXT,
    url           TEXT,
    data          TEXT,
    about         TEXT,
    created_at    TEXT NOT NULL,
    read_at       TEXT
);

CREATE INDEX rwfw_notifications_feed ON rwfw_notifications (user_id, created_at DESC, id DESC);
CREATE INDEX rwfw_notifications_created ON rwfw_notifications (created_at);
CREATE INDEX rwfw_notifications_about ON rwfw_notifications (about) WHERE about IS NOT NULL;

CREATE TABLE rwfw_notification_marks (
    user_id     TEXT PRIMARY KEY,
    seen_at     TEXT,
    seen_id     TEXT,
    read_at     TEXT,
    read_id     TEXT,
    updated_at  TEXT NOT NULL
);

CREATE TABLE rwfw_notification_prefs (
    user_id       TEXT NOT NULL,
    notification  TEXT NOT NULL,
    channel       TEXT NOT NULL,
    enabled       INTEGER NOT NULL,
    updated_at    TEXT NOT NULL,
    PRIMARY KEY (user_id, notification, channel)
);
