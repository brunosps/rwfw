-- R34: how a session started (`mod_auth::entry::Method`) and when. A session of before has neither.
SET LOCAL lock_timeout = '5s';
ALTER TABLE auth_sessions ADD COLUMN auth_method TEXT;
ALTER TABLE auth_sessions ADD COLUMN authenticated_at TIMESTAMPTZ;
