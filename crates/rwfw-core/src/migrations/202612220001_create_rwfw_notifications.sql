-- The notifications of R26: the rows of the bell, written in the sender's transaction; each
-- user's marks (what the bell showed as seen, and "mark all as read"); and the opt-out. The
-- guide is docs/NOTIFICATIONS.md; the SQL lives in rwfw_core::notifications, and every time in
-- it comes from the statement (the app's clock), not from a DEFAULT.
--
-- No row-level security, as the other tables of the core: a sender writes rows of other users,
-- and the worker deletes across tenants. Every read of the core filters by user_id. The rows
-- hold the text of the notice as it was sent, personal data the worker's maintenance deletes
-- after notifications.keep_days. Only `read_at` changes in a row, and it is in no index: with
-- the room left on each page, its update is HOT.

CREATE TABLE public.rwfw_notifications (
    id            UUID PRIMARY KEY,           -- UUIDv7
    delivery_id   UUID NOT NULL,              -- one send_in: the same in its rows and jobs
    user_id       UUID NOT NULL,
    tenant_id     TEXT NOT NULL DEFAULT '',   -- the scope of the sender
    notification  TEXT NOT NULL,              -- shop.order_shipped
    title         TEXT NOT NULL,
    body          TEXT,
    url           TEXT,                       -- a path of the app
    data          JSONB,
    about         TEXT,                       -- whom it speaks of: forget_about
    created_at    TIMESTAMPTZ NOT NULL,
    read_at       TIMESTAMPTZ
) WITH (fillfactor = 80);

-- The list, by key (never OFFSET); the badge; "mark all as read".
CREATE INDEX rwfw_notifications_feed
    ON public.rwfw_notifications (user_id, created_at DESC, id DESC);
-- The prune.
CREATE INDEX rwfw_notifications_created ON public.rwfw_notifications (created_at);
-- forget_about.
CREATE INDEX rwfw_notifications_about ON public.rwfw_notifications (about)
    WHERE about IS NOT NULL;

-- One row per user: the newest notification seen (the bell opened) and the newest read by
-- "mark all as read", each as the (created_at, id) of the row. A mark never moves back.
CREATE TABLE public.rwfw_notification_marks (
    user_id     UUID PRIMARY KEY,
    seen_at     TIMESTAMPTZ,
    seen_id     UUID,
    read_at     TIMESTAMPTZ,
    read_id     UUID,
    updated_at  TIMESTAMPTZ NOT NULL
) WITH (fillfactor = 80);

-- The opt-out: no row is on. `notification` is a name, or `*` for every notification of the
-- channel; the row of the name wins over the row of `*`.
CREATE TABLE public.rwfw_notification_prefs (
    user_id       UUID NOT NULL,
    notification  TEXT NOT NULL,
    channel       TEXT NOT NULL,
    enabled       BOOLEAN NOT NULL,
    updated_at    TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (user_id, notification, channel)
);
