-- #1735（docs/simple-tag-setup-design.md §4.3）: 収集グループの書込みの列名
-- `collection_groups.default_writable` を `writable` に替える。値・制約
-- （NOT NULL DEFAULT 1、0/1 の CHECK）はそのまま。
--
-- 名前を替えるだけで、この列の使い方はこの migration では変わらない。外へ見える
-- JSON の名前（`defaultWritable`）もそのまま。
--
-- `RENAME COLUMN` 1 本でよい: 表の再構築は要らず、トリガー・索引・FK は残る。
ALTER TABLE collection_groups RENAME COLUMN default_writable TO writable;
