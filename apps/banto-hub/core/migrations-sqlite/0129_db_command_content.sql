-- #1710: 重複した登録で、既にある行が送られた内容と同じかを監査に残す。
-- resend が automatic の定義の duplicate だけが値を持つ。
ALTER TABLE hub_db_audit ADD COLUMN content TEXT CHECK (content IN ('match', 'mismatch', 'unverified'));
