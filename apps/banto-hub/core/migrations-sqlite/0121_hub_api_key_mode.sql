-- スコープが空かどうか、admin・ingest だけかどうかによらず、既存キーの判定を変えない。
-- 更新前の Hub が発行した場合も legacy。新しい Hub は発行時に方式を明示する。
ALTER TABLE api_keys ADD COLUMN mode TEXT NOT NULL DEFAULT 'legacy'
    CHECK (mode IN ('legacy', 'published'));
