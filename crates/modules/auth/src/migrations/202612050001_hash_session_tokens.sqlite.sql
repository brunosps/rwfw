-- S01: auth_sessions.token holds the SHA-256 (lowercase hex) of the session cookie, never the cookie.
-- SQLite has no SHA-256 function, so the sessions stored in clear text are dropped and everyone signs
-- in again once.
DELETE FROM auth_sessions;
