-- 適用した人のアカウント（#1439 P5a、設計 §6「P5a で決めたこと」）。ACK のイベントの
-- `actor_account_id`・`actor_account_uid`（0103・0104）と同じ形で、適用済みの写しにも残す。
-- `applied_by` は利用者名（表示用）、`applied_by_account_id` はこの DB の中の `users.id`、
-- `applied_by_account_uid` は使い回さない `users.account_uid`（長期の集約で人を同定する鍵）。
-- 適用の記録の正本は同じトランザクションで書く `events` の `definitionsApplied` の行。
ALTER TABLE applied_definitions ADD COLUMN applied_by_account_id INTEGER;
ALTER TABLE applied_definitions ADD COLUMN applied_by_account_uid TEXT;
