-- #1710: 無人の送り直しを認めた定義の結果不明と、受付の自動再開。
-- 受け付けたときの定義の値。NULL（更新の前の行）は manual とみなす。
ALTER TABLE hub_db_audit ADD COLUMN resend TEXT CHECK (resend IN ('manual', 'automatic'));
-- automatic の登録で、応答が結果不明だったか、処理中に Hub が止まった。監査の結果とは別に残す。
ALTER TABLE hub_db_audit ADD COLUMN unknown_reply INTEGER NOT NULL DEFAULT 0;
CREATE INDEX hub_db_commands_unknown_reply ON hub_db_audit(resource_id, at) WHERE unknown_reply = 1;
-- 管理者が選んだときだけ 1。人の確認が要る停止で 0 に戻す。
ALTER TABLE hub_db_command_control ADD COLUMN auto_resume INTEGER NOT NULL DEFAULT 0;
