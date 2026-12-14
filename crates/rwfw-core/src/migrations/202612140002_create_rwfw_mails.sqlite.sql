-- The mail ledger (R22), SQLite's twin of the Postgres table: the id and the times are text
-- (the times as Sql::time writes them: RFC 3339, milliseconds, +00:00), the JSON is text.

CREATE TABLE rwfw_mails (
    id            TEXT PRIMARY KEY,
    mailable      TEXT NOT NULL,
    tenant_id     TEXT NOT NULL DEFAULT '',
    job_id        INTEGER,
    message_id    TEXT NOT NULL,
    sender        TEXT NOT NULL,
    recipients    TEXT NOT NULL,
    sent_to       TEXT,
    subject       TEXT NOT NULL,
    state         TEXT NOT NULL,
    reason        TEXT,
    run           INTEGER,
    transport     TEXT,
    uncertain_on  TEXT,
    provider_id   TEXT,
    attempts      INTEGER NOT NULL DEFAULT 0,
    last_error    TEXT,
    created_at    TEXT NOT NULL,
    sent_at       TEXT,
    updated_at    TEXT NOT NULL,
    CONSTRAINT rwfw_mails_state CHECK (state IN
        ('queued', 'sending', 'sent', 'failed', 'uncertain', 'skipped', 'cancelled'))
);

CREATE INDEX rwfw_mails_updated_at ON rwfw_mails (updated_at);
CREATE INDEX rwfw_mails_tenant_created ON rwfw_mails (tenant_id, created_at)
    WHERE tenant_id <> '';
CREATE INDEX rwfw_mails_open ON rwfw_mails (state, job_id)
    WHERE state IN ('queued', 'sending');
