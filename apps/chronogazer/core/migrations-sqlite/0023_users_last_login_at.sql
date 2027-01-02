-- The last login (Issue #1351): NULL = no login recorded (every existing row:
-- a login before this column existed is not known), otherwise when the
-- account last logged in with its password, in the format of `created_at`
-- (`datetime('now')`). Written only where a password login succeeded; the
-- write moves neither `version`, `updated_at` nor `auth_epoch`.
ALTER TABLE users ADD COLUMN last_login_at TEXT;
