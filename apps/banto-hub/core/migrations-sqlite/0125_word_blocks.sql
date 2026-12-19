-- #1583 語ごとのタグは作らない。共有テーブルの変更を守るトリガは
-- banto-tags のマイグレーション後に登録する。
CREATE TABLE hub_word_blocks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    connection_id INTEGER NOT NULL,
    address TEXT NOT NULL,
    word_count INTEGER NOT NULL CHECK(word_count BETWEEN 1 AND 16777216),
    writable INTEGER NOT NULL CHECK(writable IN (0,1)),
    timing TEXT CHECK(timing IS NULL OR json_valid(timing))
);
CREATE INDEX hub_word_blocks_connection ON hub_word_blocks(connection_id);

-- 既存の書込み監査と変更順を共有する。語数・分割の経過は detail に置く。
ALTER TABLE hub_write_audit ADD COLUMN word_pending INTEGER NOT NULL DEFAULT 0 CHECK(word_pending IN (0,1));
CREATE INDEX hub_word_pending ON hub_write_audit(id) WHERE word_pending=1;
CREATE TRIGGER hub_word_preserve_pending BEFORE DELETE ON hub_write_audit
WHEN OLD.word_pending=1
BEGIN SELECT RAISE(ABORT,'word_block: unfinished write'); END;
