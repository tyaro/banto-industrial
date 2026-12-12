-- Per-owner UI settings, without `users` (ADR-0042 段 B6a/B6c). The standard
-- set's table (its 0014) ties an account's rows to `users(id)` through
-- `user_id`; a joining app has no `users`, so this table has neither that
-- column nor the foreign key. Every other column is the same.
--
-- `owner` names who the value belongs to: `grant:<kind>` for a grant session,
-- `local` for the desktop's no-login session, and `sub:<account_uid>` for a
-- person who logged in through the issuer - `account_uid` is the assertion's
-- `sub`. Such a row carries `account_uid` too, and the CHECK keeps the two
-- columns from disagreeing. `acct:<users.id>` (the standard set's owner of an
-- account) is refused: there is no `users.id` here.
--
-- The column and the CHECK are placed now because SQLite cannot add a table
-- CHECK later; the service writes `sub:` owners from 段 B6d on.
CREATE TABLE ui_settings (
    owner       TEXT NOT NULL,
    key         TEXT NOT NULL,
    value       TEXT NOT NULL,
    revision    TEXT NOT NULL,
    account_uid TEXT,
    updated_at  TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (owner, key),
    CONSTRAINT ui_settings_owner_matches_account CHECK (
        (account_uid IS NULL AND owner NOT LIKE 'sub:%' AND owner NOT LIKE 'acct:%')
        OR (account_uid IS NOT NULL AND owner = 'sub:' || account_uid)
    )
);
