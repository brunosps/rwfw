-- R40: a blocked account. Nobody is until someone blocks them.

-- Since when, who blocked it and why.
ALTER TABLE auth_users ADD COLUMN blocked_at TEXT;
ALTER TABLE auth_users ADD COLUMN blocked_by TEXT;
ALTER TABLE auth_users ADD COLUMN blocked_reason TEXT;
