-- The auth mode of a new database of a joining app, written explicitly
-- (ADR-0042 段 B6a, the owner's decision 1): no login, with the no-login
-- session's role `admin`. A joining app keeps the no-login mode per app, and
-- the app never fills these two keys with a default when it reads them - a
-- database without them does not start - so they are inserted here, once.
--
-- Fixed values: unlike the standard set's 0015 this does not look at `users`
-- (there is none). Rows that are already there are kept (ON CONFLICT DO
-- NOTHING): a migration never overrides a setting someone saved.
INSERT INTO settings (key, value) VALUES ('auth.disabled', 'true')
ON CONFLICT(key) DO NOTHING;

INSERT INTO settings (key, value) VALUES ('auth.disabled_role', 'admin')
ON CONFLICT(key) DO NOTHING;
