-- The features of R31, SQLite's twin: the time is the text of Sql::time.

CREATE TABLE rwfw_features (
    name       TEXT PRIMARY KEY NOT NULL,
    enabled    INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    reason     TEXT,
    changed_at TEXT NOT NULL
);
