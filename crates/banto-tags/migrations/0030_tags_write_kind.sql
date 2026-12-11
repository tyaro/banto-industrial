-- #1502 段 1a（docs/hub/hub-heartbeat-write-design.md §3.1）: タグの書込みの種類
-- `tags.write_kind`（`normal` か `heartbeat`）。生存信号（PLC が Hub の生存を見る
-- ための周期的な書込み）として扱うタグを `heartbeat` にする。既定は `normal`
-- （既存のタグは全て通常の書込み）。
--
-- `heartbeat` は `writable` が真のタグだけに付けられる。これは保存の検証
-- （`banto_tags::validate_tag_input`、422・`writeKind`）で守り、SQL の CHECK には
-- しない（`writable` を参照する CHECK は ADD COLUMN では付けられず、表の作り直しが
-- 要る。#1468 の注意のとおり `tags` を作り直す migration は避ける）。
--
-- 0013 と同じ理由でプレーンな `ADD COLUMN` 1 本にする: 追加する CHECK は新規列
-- 自身しか参照しないので、表の再構築は不要。
ALTER TABLE tags
    ADD COLUMN write_kind TEXT NOT NULL DEFAULT 'normal'
    CHECK (write_kind IN ('normal', 'heartbeat'));
