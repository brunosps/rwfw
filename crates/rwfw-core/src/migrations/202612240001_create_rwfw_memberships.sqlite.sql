-- The memberships of R33, SQLite's twin: `user_id` holds the UUID as the driver writes it (a
-- 16-byte blob), `created_at` the text of Sql::time.

CREATE TABLE rwfw_memberships (
    tenant_id      TEXT NOT NULL DEFAULT '',
    resource_kind  TEXT NOT NULL,
    resource_id    TEXT NOT NULL,
    user_id        BLOB NOT NULL,
    role           TEXT NOT NULL,
    created_at     TEXT NOT NULL,
    PRIMARY KEY (tenant_id, resource_kind, resource_id, user_id, role)
);

CREATE INDEX rwfw_memberships_user ON rwfw_memberships (user_id, resource_kind);
