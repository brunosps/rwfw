-- R39: the second factor of an account, its recovery codes and its log.

-- Since when the account has a second factor.
ALTER TABLE auth_users ADD COLUMN second_factor_at TEXT;

-- The authenticator of an account: its secret, encrypted, the last step a code of it was taken
-- from, and the wrong codes since the last right one.
CREATE TABLE auth_second_factors (
    user_id    TEXT PRIMARY KEY NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    secret     TEXT NOT NULL,
    last_step  INTEGER NOT NULL,
    failures   INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE TABLE auth_recovery_codes (
    user_id    TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    code_hash  TEXT NOT NULL,
    used_at    TEXT,
    PRIMARY KEY (user_id, code_hash)
);

CREATE TABLE auth_second_factor_events (
    id         TEXT PRIMARY KEY NOT NULL,
    user_id    TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    event      TEXT NOT NULL,
    actor      TEXT NOT NULL,
    reason     TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX auth_second_factor_events_user ON auth_second_factor_events (user_id, created_at);
