-- S01: auth_sessions.token holds the SHA-256 (lowercase hex) of the session cookie, never the cookie.
-- Rows written by RWFW up to 0.1.0-alpha.7 hold the raw token, two UUIDv4 without hyphens: hash them
-- in place so nobody is signed out. Rows in any other shape (an app that already stored the hash) stay
-- as they are; a stored hash matches this pattern by chance once in 4096 rows, and that session ends.
UPDATE auth_sessions
SET token = encode(sha256(convert_to(token, 'UTF8')), 'hex')
WHERE token ~ '^([0-9a-f]{12}4[0-9a-f]{3}[89ab][0-9a-f]{15}){2}$';

DELETE FROM auth_sessions WHERE expires_at <= NOW();

COMMENT ON COLUMN auth_sessions.token IS 'SHA-256 (lowercase hex) of the rwfw_session cookie value';
