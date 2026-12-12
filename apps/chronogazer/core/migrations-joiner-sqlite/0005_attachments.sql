-- Generic file/image attachments: the same table as the standard set's
-- 0006_attachments.sql (see that file and docs/design/attachments-plan.md
-- section 3.2). Optional: `pnpm scaffold` removes this file together with the
-- standard set's when it removes the attachments feature.
--
-- Not one of the set's required tables (`MigrationSet::required_tables`), as
-- in the standard set.
CREATE TABLE attachments (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  resource      TEXT    NOT NULL,
  resource_id   TEXT    NOT NULL,
  file_name     TEXT    NOT NULL,
  mime          TEXT    NOT NULL,
  size_bytes    INTEGER NOT NULL,
  sha256        TEXT    NOT NULL,
  has_thumbnail INTEGER NOT NULL DEFAULT 0,
  created_at    TEXT    NOT NULL,
  created_by    TEXT
);
CREATE INDEX idx_attachments_record ON attachments(resource, resource_id);
