-- #1306 段 2b ②（2026-12-06 オーナー決定、docs/chronogazer/historian-archive-design.md §5
-- 「段 2b の規則」）: 記録計の側のタグごとの積算の設定。
-- ヒストリアンの集計（banto-tarchive）は設定に依らない統計だけを持ち、積算の見方
-- （率を時間で積む・リングカウンタの一周で補正する）は読み手がこの設定を当てて決める。
-- 収集には影響しない（読むのは将来の集計の読み出しだけ）。
--
-- - **既定は設定なし = 行が無い**（`kind = 'none'` と同じ扱い）。版は行が無ければ 0。
-- - `kind`: 'none' | 'rate'（率の積算。`rate_unit` が要る）| 'ringCounter'
--   （リングカウンタ。`ring_size` が要る）。検証（kind と各列の組み合わせ・有限で
--   正の `ring_size`・対象タグの存在・文字列/bool タグには付けない）は
--   `src/tag_integration.rs` の 1 か所で行う。
-- - `ring_size`: 一周の大きさ（記録した値の単位）。`rate_unit`: 'perSecond' |
--   'perMinute' | 'perHour'。
-- - `revision` は楽観ロック用の版。作成で 1、更新のたびに +1。
--
-- ## `recorder_tag_settings`（0102）と別の表にした理由
--
-- しきい値の PUT は全項目置換で、同じ行・同じ版を共有すると、古い画面からの
-- しきい値の保存がこちらの設定を巻き込んで消したり、版の食い違いで互いに弾き
-- 合ったりする。保存の単位ごとに表と版を分ける。
--
-- ## FK を張らない理由
--
-- 0102 と同じ（banto-tags の migration は `tags` を作り直すことがあり、この app から
-- FK を張ると上流の migration が落ちる）。タグの削除と一緒にこの行を消すのは
-- `DisplayGroupService::delete_tag_unless_referenced` の `BEGIN IMMEDIATE` の中。
-- `tags.id` は AUTOINCREMENT なので ID の再利用で古い設定が付くことは無い。
CREATE TABLE recorder_tag_integration (
  tag_id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,
  ring_size REAL,
  rate_unit TEXT,
  revision INTEGER NOT NULL DEFAULT 1,
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
