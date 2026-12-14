-- The cache, the rate limits and the outbound budgets (R21), SQLite's twin of the Postgres
-- tables. The times are INTEGER microseconds since 1970, not the text of Sql::time: the GCRA
-- counts in integers, and an interval below a millisecond (a million a second) must not round
-- to zero. 0 (1970) stands for "long ago". BINARY collation already compares bytes.

CREATE TABLE rwfw_cache (
    tenant_id   TEXT NOT NULL DEFAULT '',
    key         TEXT NOT NULL,
    value       BLOB,
    written_at  INTEGER NOT NULL,
    fresh_until INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, key)
);

CREATE TABLE rwfw_rate_limits (
    name    TEXT NOT NULL,
    key     TEXT NOT NULL,
    tat     INTEGER NOT NULL,
    allowed INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (name, key)
);

CREATE TABLE rwfw_budgets (
    name         TEXT NOT NULL,
    partition    TEXT NOT NULL DEFAULT '',
    tat          INTEGER NOT NULL DEFAULT 0,
    allowed      INTEGER NOT NULL DEFAULT 1,
    paused_until INTEGER,
    pause_reason TEXT,
    probe_until  INTEGER,
    probe_holder TEXT,
    failures     INTEGER NOT NULL DEFAULT 0,
    failed_at    INTEGER,
    PRIMARY KEY (name, partition),
    CONSTRAINT rwfw_budgets_pause_reason CHECK (pause_reason IN ('retry_after', 'circuit'))
);

CREATE TABLE rwfw_budget_slots (
    name        TEXT NOT NULL,
    partition   TEXT NOT NULL DEFAULT '',
    slot        INTEGER NOT NULL,
    holder      TEXT,
    lease_until INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (name, partition, slot)
);

CREATE TABLE rwfw_budget_spend (
    name         TEXT NOT NULL,
    partition    TEXT NOT NULL DEFAULT '',
    period_start TEXT NOT NULL,
    spent        INTEGER NOT NULL DEFAULT 0,
    reserved     INTEGER NOT NULL DEFAULT 0,
    cap          INTEGER NOT NULL,
    PRIMARY KEY (name, partition, period_start),
    CONSTRAINT rwfw_budget_spend_spent CHECK (spent >= 0),
    CONSTRAINT rwfw_budget_spend_reserved CHECK (reserved >= 0)
);

CREATE TABLE rwfw_budget_reservations (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    partition    TEXT NOT NULL DEFAULT '',
    period_start TEXT NOT NULL,
    amount       INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL
);
CREATE INDEX rwfw_budget_reservations_due ON rwfw_budget_reservations (name, partition, expires_at);

ALTER TABLE rwfw_jobs ADD COLUMN waits INTEGER NOT NULL DEFAULT 0;
