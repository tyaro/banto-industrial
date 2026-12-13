-- The audit log, as the standard set has it after its 0005, 0008, 0010 and
-- 0017 (see those files for the why of each column): one CREATE TABLE here,
-- because this set starts after all of them. Same columns, in the same order,
-- and the same indexes.
--
-- In a joining app `actor_id` is always NULL (there is no `users` row to
-- point at); the person is `actor_uid`, the assertion's `sub` - the issuer's
-- `account_uid` (ADR-0042 section 8). No foreign key anywhere: an entry
-- outlives the account. A record only - never an input to authorization.
CREATE TABLE audit_log (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts TEXT NOT NULL DEFAULT (datetime('now')),
  actor_username TEXT,
  actor_id INTEGER,
  actor_role TEXT,
  actor_kind TEXT,
  action TEXT NOT NULL,
  resource TEXT NOT NULL,
  entity_id TEXT,
  detail TEXT,
  origin TEXT NOT NULL,
  result TEXT NOT NULL DEFAULT 'ok',
  pending_id TEXT,
  record_resource TEXT GENERATED ALWAYS AS (
    COALESCE(
      CASE WHEN json_valid(detail) THEN
        CASE WHEN json_type(detail, '$.parentResource') = 'text'
          AND json_type(detail, '$.parentId') = 'text'
        THEN CAST(json_extract(detail, '$.parentResource') AS TEXT) END
      END,
      resource
    )
  ) VIRTUAL,
  record_id TEXT GENERATED ALWAYS AS (
    COALESCE(
      CASE WHEN json_valid(detail) THEN
        CASE WHEN json_type(detail, '$.parentResource') = 'text'
          AND json_type(detail, '$.parentId') = 'text'
        THEN CAST(json_extract(detail, '$.parentId') AS TEXT) END
      END,
      entity_id
    )
  ) VIRTUAL,
  actor_uid TEXT
);

CREATE INDEX idx_audit_log_ts ON audit_log(ts);
CREATE INDEX idx_audit_log_actor ON audit_log(actor_username);
CREATE INDEX idx_audit_log_resource ON audit_log(resource, entity_id);
CREATE UNIQUE INDEX idx_audit_log_pending_id ON audit_log(pending_id);
CREATE INDEX idx_audit_log_record_scope ON audit_log(record_resource, record_id);
CREATE INDEX idx_audit_log_actor_uid ON audit_log(actor_uid);
