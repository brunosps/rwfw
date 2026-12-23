-- SQLite's twin: times are text, as in demo_exports.
CREATE TABLE IF NOT EXISTS demo_files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    locator TEXT NOT NULL,
    filename TEXT NOT NULL,
    byte_size INTEGER NOT NULL,
    content_type TEXT NOT NULL,
    created_at TEXT NOT NULL
)
