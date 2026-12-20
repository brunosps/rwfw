CREATE TABLE IF NOT EXISTS demo_exports (
    id INTEGER PRIMARY KEY,
    row_count INTEGER NOT NULL,
    percent INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
)
