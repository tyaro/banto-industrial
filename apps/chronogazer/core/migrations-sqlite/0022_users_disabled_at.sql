-- Disabling an account (Issue #1351): NULL = enabled (every existing row),
-- otherwise when the account was disabled, in the format of `created_at`
-- (`datetime('now')`). A disabled account cannot log in, its sessions end
-- (the same UPDATE advances `auth_epoch`) and it is not counted as an
-- administrator that can log in. Its audit rows and its row stay.
ALTER TABLE users ADD COLUMN disabled_at TEXT;
