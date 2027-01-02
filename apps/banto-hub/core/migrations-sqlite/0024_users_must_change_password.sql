-- Forcing a password change (Issue #1351): 0 = no (every existing row), 1 =
-- the account must change its password before it may do anything else. An
-- administrator sets it when creating an account or resetting a password, or
-- on its own (then the same UPDATE advances `auth_epoch`); the account's own
-- successful password change clears it. INTEGER 0/1 like
-- `attachments.has_thumbnail` (0006); the app reads it as a boolean.
ALTER TABLE users ADD COLUMN must_change_password INTEGER NOT NULL DEFAULT 0;
