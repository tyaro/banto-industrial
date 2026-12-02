-- #1280（2026-12-02 オーナー決定、docs/hub/hub-manual-write-design.md §5）:
-- `hub_write_audit` に、書き込みの口 `channel` と、管理 UI の操作者の列
-- `actor_username`・`actor_id`・`actor_kind` を足し、主体を「API キー」か
-- 「管理 UI のセッション」のどちらかにする。
--
-- - `channel`: `rest` / `grpc` / `mcp` / `admin_ui` / `api`。NOT NULL。`api` は
--   0113 より前の API キーの書き込み（REST・gRPC・MCP を区別できない。§8 の Q4）と、
--   拒否のあふれの行（どのキー・どの口の拒否かを数えない行。`crate::write_audit`）。
-- - `api_key_id`: NULL を許す。`channel <> 'admin_ui'` のときだけ入る。
-- - `api_key_name_snapshot`: NOT NULL を外す（管理 UI の行には無い）。
-- - `actor_username`・`actor_id`・`actor_kind`: 管理 UI の操作者。要求の
--   `AuditActor` をそのまま写す（`actor_kind` は `account` か `grant:commissioning`）。
--
-- CHECK: `(channel = 'admin_ui') = (api_key_id IS NULL)`。さらに `channel = 'admin_ui'`
-- なら `actor_username` と `actor_kind` が NOT NULL。
--
-- 0107・0109 と同じ手順で、CHECK を変えるため表を作り直して行を写す。0108 の
-- `api_key_prefix_snapshot`、0111 の `correlation_id`・`operator_claim`、0112 の
-- `change_seq` も写す。`DROP TABLE` は 0112 のトリガと索引も消すので、下で作り直す
-- （0112 の header。試験 `the_change_seq_triggers_survive_on_the_latest_schema`）。
-- `id` を写すので AUTOINCREMENT の続き番号も保たれる（`sqlite_sequence` は写した
-- 最大の `id` から続く）。
CREATE TABLE hub_write_audit_new (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts TEXT NOT NULL DEFAULT (datetime('now')),
  api_key_id INTEGER,
  api_key_name_snapshot TEXT,
  tag_id INTEGER NOT NULL,
  external_name_snapshot TEXT NOT NULL,
  value_requested REAL,
  action TEXT NOT NULL CHECK (action IN ('write', 'rate_limit_tripped')),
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
  api_key_prefix_snapshot, correlation_id, operator_claim, change_seq, channel
)
SELECT
  id, ts, api_key_id, api_key_name_snapshot, tag_id, external_name_snapshot,
  value_requested, action, result, detail, value_requested_text,
  api_key_prefix_snapshot, correlation_id, operator_claim, change_seq, 'api'
FROM hub_write_audit;

DROP TABLE hub_write_audit;

ALTER TABLE hub_write_audit_new RENAME TO hub_write_audit;

CREATE INDEX idx_hub_write_audit_ts ON hub_write_audit(ts);
CREATE INDEX idx_hub_write_audit_tag ON hub_write_audit(tag_id);
CREATE UNIQUE INDEX idx_hub_write_audit_change_seq ON hub_write_audit(change_seq);

-- 0112 と同じトリガ（中身は変えない。理由と再帰しないことは 0112 の header）。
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
