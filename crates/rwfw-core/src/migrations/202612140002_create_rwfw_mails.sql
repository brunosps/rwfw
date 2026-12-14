-- The mail ledger (R22): one row per mail, written in the sender's transaction when it is
-- enqueued, then by the worker at the point of no return (`sending`) and at the outcome. The
-- guide is docs/MAIL.md; the SQL lives in rwfw_core::mail::ledger, and every time in it comes
-- from the statement (the app's clock), not from a DEFAULT.
--
-- No row-level security here: the worker reads across tenants, as with rwfw_jobs. The rows hold
-- addresses, which are personal data: the worker's maintenance deletes the final ones after
-- mail.keep_days.

CREATE TABLE public.rwfw_mails (
    id            UUID PRIMARY KEY,
    mailable      TEXT NOT NULL,
    tenant_id     TEXT NOT NULL DEFAULT '',
    job_id        BIGINT,
    message_id    TEXT NOT NULL,
    sender        TEXT NOT NULL,
    recipients    JSONB NOT NULL,
    sent_to       JSONB,
    subject       TEXT NOT NULL,
    state         TEXT NOT NULL,
    reason        TEXT,
    run           INTEGER,
    transport     TEXT,
    uncertain_on  TEXT,
    provider_id   TEXT,
    attempts      INTEGER NOT NULL DEFAULT 0,
    last_error    TEXT,
    created_at    TIMESTAMPTZ NOT NULL,
    sent_at       TIMESTAMPTZ,
    updated_at    TIMESTAMPTZ NOT NULL,
    CONSTRAINT rwfw_mails_state CHECK (state IN
        ('queued', 'sending', 'sent', 'failed', 'uncertain', 'skipped', 'cancelled'))
);

-- The prune: final rows by their last change.
CREATE INDEX rwfw_mails_updated_at ON public.rwfw_mails (updated_at);
-- `rwfw mail list --tenant`.
CREATE INDEX rwfw_mails_tenant_created ON public.rwfw_mails (tenant_id, created_at)
    WHERE tenant_id <> '';
-- The reconciliation and /health's overdue: the open rows, with their job.
CREATE INDEX rwfw_mails_open ON public.rwfw_mails (state, job_id)
    WHERE state IN ('queued', 'sending');
