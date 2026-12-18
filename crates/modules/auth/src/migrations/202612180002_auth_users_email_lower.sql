-- R22a: the search of an account by its email goes by lower(email). Outside a transaction, so the
-- index is built without holding the writes. A build that fails leaves an INVALID index of this
-- name: drop it (DROP INDEX CONCURRENTLY auth_users_email_lower) and run migrate again.
CREATE INDEX CONCURRENTLY auth_users_email_lower ON auth_users (lower(email))
