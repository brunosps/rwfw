ALTER TABLE auth_users ADD COLUMN email_verified_at TEXT;
ALTER TABLE auth_users ADD COLUMN credentials_changed_at TEXT;

CREATE TABLE auth_tokens (
    id          TEXT PRIMARY KEY NOT NULL,
    purpose     TEXT NOT NULL,
    token_hash  TEXT NOT NULL UNIQUE,
    user_id     TEXT REFERENCES auth_users(id) ON DELETE CASCADE,
    email       TEXT NOT NULL,
    email_key   TEXT NOT NULL,
    data        TEXT,
    created_at  TEXT NOT NULL,
    expires_at  TEXT NOT NULL
);
CREATE INDEX auth_tokens_user ON auth_tokens (user_id, purpose);
CREATE INDEX auth_tokens_email_key ON auth_tokens (email_key, purpose);
CREATE INDEX auth_tokens_expires_at ON auth_tokens (expires_at);
