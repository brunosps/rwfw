-- The presence of R25: one row per connection opened with `.presence(..)` (a socket or a data
-- stream), kept by the presence actor of its instance. The guide is docs/SOCKETS.md; the SQL
-- lives in rwfw_core::streams::presence.
--
-- No row-level security: the key belongs to the app, not to a tenant. Only columns that never
-- change are indexed, and the table leaves room on each page, so the renewals stay HOT.

CREATE TABLE public.rwfw_presence (
    id          UUID PRIMARY KEY,          -- the connection
    key         TEXT NOT NULL,             -- device:7
    channels    TEXT NOT NULL,             -- JSON: the channels told when the key comes and goes
    instance    UUID NOT NULL,             -- the process that keeps the row
    closing     BOOLEAN NOT NULL DEFAULT FALSE,
    opened_at   TIMESTAMPTZ NOT NULL,
    -- The latest the row may live, whatever the renewals: opened_at + 1.2 × max_lifetime_secs.
    ends_at     TIMESTAMPTZ NOT NULL,
    expires_at  TIMESTAMPTZ NOT NULL
) WITH (fillfactor = 50);

CREATE INDEX rwfw_presence_key ON public.rwfw_presence (key);
CREATE INDEX rwfw_presence_instance ON public.rwfw_presence (instance);
