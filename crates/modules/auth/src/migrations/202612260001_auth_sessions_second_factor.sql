-- R39: the second step of a sign-in, and the confirmation before a sensitive action. Alone, because
-- a request locks this table before auth_users: 202612260002 changes the other.
SET LOCAL lock_timeout = '5s';

-- When the session passed the second step, and when its person confirmed last.
ALTER TABLE auth_sessions ADD COLUMN second_factor_at TIMESTAMPTZ;
ALTER TABLE auth_sessions ADD COLUMN confirmed_at TIMESTAMPTZ;
