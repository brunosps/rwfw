-- R36: the sign-in of each organization of the app: its OpenID Connect provider, and the email
-- domains whoever runs the app confirmed are the organization's.
CREATE TABLE auth_org_connections (
    id            UUID PRIMARY KEY,
    -- The organization, as the app calls it.
    org           TEXT NOT NULL UNIQUE,
    name          TEXT NOT NULL,
    issuer        TEXT NOT NULL,
    client_id     TEXT NOT NULL,
    -- Encrypted, and bound to the id.
    client_secret TEXT NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL,
    updated_at    TIMESTAMPTZ NOT NULL
);

-- Only confirmed domains have a row. A domain is of one connection.
CREATE TABLE auth_org_domains (
    domain        TEXT PRIMARY KEY,
    connection_id UUID NOT NULL REFERENCES auth_org_connections(id) ON DELETE CASCADE,
    confirmed_by  TEXT NOT NULL,
    confirmed_at  TIMESTAMPTZ NOT NULL
);
CREATE INDEX auth_org_domains_connection ON auth_org_domains (connection_id);
