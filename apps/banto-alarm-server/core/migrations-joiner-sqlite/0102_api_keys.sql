-- 警報サーバーの API キー（docs/alarm-server/alarm-server-design.md §6「P4a で決めたこと」、
-- #1439 P4a）。列は banto-hub の `0101_api_keys.sql`・ChronoGazer の `0103_api_keys.sql` と
-- 同じ（発行・照合の SQL は共有 crate `banto-api-keys` が一つだけ持つため）。列の意味は
-- 共有 crate の doc を参照。`tripped_at`（一時停止）は警報サーバーでは使わないが、共有の
-- SQL を一つにするため列は持つ。
CREATE TABLE api_keys (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL UNIQUE,
  prefix TEXT NOT NULL UNIQUE,
  key_hash TEXT NOT NULL,
  scopes TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  last_used_at TEXT,
  revoked_at TEXT,
  tripped_at TEXT,
  expires_at TEXT
);
