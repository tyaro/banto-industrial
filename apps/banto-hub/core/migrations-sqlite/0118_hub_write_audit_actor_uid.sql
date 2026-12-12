-- 共通認証 I5。認可時の利用者の account_uid を保存し、削除後も監査に残す。
-- 0017 と同じく、旧行・API キー・grant には NULL を残す。名前や数値 ID から補完しない。
ALTER TABLE hub_write_audit ADD COLUMN actor_uid TEXT
  CHECK (actor_uid IS NULL OR (channel = 'admin_ui' AND actor_kind IS 'account'));

CREATE INDEX idx_hub_write_audit_actor_uid ON hub_write_audit(actor_uid);
