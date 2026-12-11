-- #1502 段 1a（docs/hub/hub-heartbeat-write-design.md §4.1、2026-12-11）:
-- `hub_write_audit.action` の CHECK に `heartbeat` を足す（生存信号の書込みの行。
-- 通常の書込みの行 `write` と分けて一覧で絞れるようにする）。段 1a では値を書く側は
-- まだ無く、段 1 の続きの PR が `heartbeat` の行を書く。
--
-- CHECK を変えるので 0107・0109・0113 と同じ表の作り直し。列（0113 の `channel`・
-- 操作者の列まで全部）・索引（0112 の UNIQUE `change_seq` を含む）・トリガ・
-- `sqlite_sequence` の引き継ぎは 0113 のまま。**今後 `hub_write_audit` を作り直す
-- migration は、`change_seq` を写してトリガと索引を作り直すこと**（試験
-- `the_change_seq_triggers_survive_on_the_latest_schema`）。
CREATE TABLE hub_write_audit_new (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts TEXT NOT NULL DEFAULT (datetime('now')),
  api_key_id INTEGER,
  api_key_name_snapshot TEXT,
  tag_id INTEGER NOT NULL,
  external_name_snapshot TEXT NOT NULL,
  value_requested REAL,
  action TEXT NOT NULL CHECK (action IN ('write', 'rate_limit_tripped', 'heartbeat')),
  result TEXT NOT NULL CHECK (
    result IN ('ok', 'failed', 'uncertain', 'suppressed_disabled', 'suppressed_rate_limited', 'rejected')
  ),
  detail TEXT,
  value_requested_text TEXT,
  api_key_prefix_snapshot TEXT,
  correlation_id TEXT,
  operator_claim TEXT,
  change_seq INTEGER,
  channel TEXT NOT NULL CHECK (channel IN ('rest', 'grpc', 'mcp', 'admin_ui', 'api')),
  actor_username TEXT,
  actor_id INTEGER,
  actor_kind TEXT,
  CHECK ((channel = 'admin_ui') = (api_key_id IS NULL)),
  CHECK (channel <> 'admin_ui' OR (actor_username IS NOT NULL AND actor_kind IS NOT NULL))
);

INSERT INTO hub_write_audit_new (
  id, ts, api_key_id, api_key_name_snapshot, tag_id, external_name_snapshot,
  value_requested, action, result, detail, value_requested_text,
  api_key_prefix_snapshot, correlation_id, operator_claim, change_seq, channel,
  actor_username, actor_id, actor_kind
)
SELECT
  id, ts, api_key_id, api_key_name_snapshot, tag_id, external_name_snapshot,
  value_requested, action, result, detail, value_requested_text,
  api_key_prefix_snapshot, correlation_id, operator_claim, change_seq, channel,
  actor_username, actor_id, actor_kind
FROM hub_write_audit;

-- 旧い上限（旧い表の行が無ければ何もしない）を、新しい表の今の上限と比べて大きいほうにする。
-- 新しい表に行が 1 本も写らなかったときは行が無いので INSERT で作る。
UPDATE sqlite_sequence
   SET seq = max(seq, COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'hub_write_audit'), 0))
 WHERE name = 'hub_write_audit_new';
INSERT INTO sqlite_sequence (name, seq)
SELECT 'hub_write_audit_new', seq FROM sqlite_sequence
 WHERE name = 'hub_write_audit'
   AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'hub_write_audit_new');

DROP TABLE hub_write_audit;

ALTER TABLE hub_write_audit_new RENAME TO hub_write_audit;

CREATE INDEX idx_hub_write_audit_ts ON hub_write_audit(ts);
CREATE INDEX idx_hub_write_audit_tag ON hub_write_audit(tag_id);
CREATE UNIQUE INDEX idx_hub_write_audit_change_seq ON hub_write_audit(change_seq);

-- 0112・0113 と同じトリガ（中身は変えない。理由と再帰しないことは 0112 の header）。
CREATE TRIGGER trg_hub_write_audit_change_seq_insert
AFTER INSERT ON hub_write_audit
BEGIN
  UPDATE hub_write_audit
     SET change_seq = (SELECT COALESCE(MAX(change_seq), 0) + 1 FROM hub_write_audit)
   WHERE id = NEW.id;
END;

CREATE TRIGGER trg_hub_write_audit_change_seq_update
AFTER UPDATE OF result, detail ON hub_write_audit
BEGIN
  UPDATE hub_write_audit
     SET change_seq = (SELECT COALESCE(MAX(change_seq), 0) + 1 FROM hub_write_audit)
   WHERE id = NEW.id;
END;
