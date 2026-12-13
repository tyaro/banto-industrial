-- Config drafts (Issue #938): the same four tables as the standard set's
-- 0016_config_drafts.sql (see that file and
-- docs/design/config-draft-publish-design.md section 4.5). Optional:
-- `pnpm scaffold --preset minimal|display` removes this file together with
-- the standard set's.
--
-- `actor_id` and the lock's `holder` are records, not foreign keys, so the
-- tables do not need `users`.
CREATE TABLE config_published (
    target       TEXT PRIMARY KEY,
    value        TEXT NOT NULL,
    version      INTEGER NOT NULL,
    revision     TEXT NOT NULL,
    published_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE config_history (
    target         TEXT NOT NULL,
    version        INTEGER NOT NULL,
    value          TEXT NOT NULL,
    kind           TEXT NOT NULL,
    reverted_to    INTEGER,
    actor_username TEXT,
    actor_id       INTEGER,
    actor_kind     TEXT,
    origin         TEXT,
    comment        TEXT,
    published_at   TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (target, version)
);

CREATE TABLE config_drafts (
    target       TEXT PRIMARY KEY,
    value        TEXT NOT NULL,
    base_version INTEGER NOT NULL,
    revision     TEXT NOT NULL,
    updated_by   TEXT NOT NULL,
    updated_at   TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE config_locks (
    target         TEXT PRIMARY KEY,
    holder         TEXT NOT NULL,
    holder_name    TEXT NOT NULL,
    lease          TEXT NOT NULL,
    acquired_at_ms INTEGER NOT NULL,
    expires_at_ms  INTEGER NOT NULL
);
