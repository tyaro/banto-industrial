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
-- `id` は写すが、`sqlite_sequence`（AUTOINCREMENT の上限）は `DROP TABLE` で消える。
-- 最大 `id` の行がすでに消えた DB では、写した行の最大より旧い上限のほうが大きく、
-- そのままだと払い出し済みの監査 ID が再利用されるので、旧い上限を新しい表へ移す
-- （下の `sqlite_sequence` の 2 文）。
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
