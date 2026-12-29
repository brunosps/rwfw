-- The features of R31 (the guide is docs/FEATURES.md): a row only for what a command changed;
-- the others have the value of the code.

CREATE TABLE public.rwfw_features (
    name       TEXT PRIMARY KEY,
    enabled    BOOLEAN NOT NULL,
    reason     TEXT,
    changed_at TIMESTAMPTZ NOT NULL
);
