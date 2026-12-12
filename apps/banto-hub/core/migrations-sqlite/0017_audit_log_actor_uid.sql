-- Issue #1195 (ADR-0042 section 8): `actor_uid` is the actor's never-reused
-- `users.account_uid`. Apps that share one set of accounts (an issuer and
-- the apps that join it) write the same value for the same person, so one
-- person's rows can be found across their audit logs. `actor_id` cannot do
-- that: it is a `users.id` of one database, and a joining app has no `users`
-- row for the actor at all (`actor_id` is NULL there).
--
-- - an account session: the account's own `account_uid`;
-- - a joining app's session: the assertion's `sub` (the issuer's
--   `account_uid`);
-- - NULL for an actor that is no account (a grant, the built-in `admin`,
--   `local`, `cli`), for a row without an actor, and for EVERY row written
--   before this migration. Old rows are not backfilled here (ADR-0042, the
--   owner's decision 7): an app that is about to drop its `users` table fills
--   them in its own step before it does.
--
-- No foreign key and no UNIQUE: like `actor_id`, the entry outlives the
-- account. A record only - never an input to authorization.
ALTER TABLE audit_log ADD COLUMN actor_uid TEXT;

CREATE INDEX idx_audit_log_actor_uid ON audit_log(actor_uid);
