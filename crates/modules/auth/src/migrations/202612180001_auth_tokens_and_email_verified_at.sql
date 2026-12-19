-- R22a: the mark of a proved mailbox, the time the credentials last changed, and the tokens of the
-- links mod-auth mails (reset, invite, sign-up, confirmation, change and undo of the email). Ids and
-- times come from the app (its clock), so there is no DEFAULT.
SET LOCAL lock_timeout = '5s';
ALTER TABLE auth_users ADD COLUMN email_verified_at TIMESTAMPTZ;
ALTER TABLE auth_users ADD COLUMN credentials_changed_at TIMESTAMPTZ;

CREATE TABLE auth_tokens (
    id          UUID PRIMARY KEY,
    purpose     VARCHAR(32) NOT NULL,
    token_hash  VARCHAR(64) NOT NULL UNIQUE,
    user_id     UUID REFERENCES auth_users(id) ON DELETE CASCADE,
    email       VARCHAR(255) NOT NULL,
    email_key   VARCHAR(255) NOT NULL,
    data        TEXT,
    created_at  TIMESTAMPTZ NOT NULL,
    expires_at  TIMESTAMPTZ NOT NULL
);
CREATE INDEX auth_tokens_user ON auth_tokens (user_id, purpose);
CREATE INDEX auth_tokens_email_key ON auth_tokens (email_key, purpose);
CREATE INDEX auth_tokens_expires_at ON auth_tokens (expires_at);

COMMENT ON COLUMN auth_tokens.token_hash IS 'SHA-256 (lowercase hex) of the token in the link, never the token';
