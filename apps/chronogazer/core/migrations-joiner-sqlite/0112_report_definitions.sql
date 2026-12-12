-- #1232 段 1a（docs/chronogazer/report-design.md §3）: 帳票（日報・月報・年報）の定義。
-- 表は帳票・ページ・項目の 3 つ。検証（種類と年度の始まりの月・上限・タグの型と
-- 集計の種類・単位・桁）は `src/reports.rs` の 1 か所で行い、この表の CHECK は
-- 最後の砦（語の取り違えの防止）に留める。
--
-- - `reports.kind`: 'daily' | 'monthly' | 'yearly'。名前は一意。
-- - `reports.title`: NULL は「名前を表題にする」。
-- - `reports.stamp_labels`: 押印の欄の見出しの JSON 配列（0〜6 個）。
-- - `reports.fiscal_year_start_month`: 年報だけ 1〜12。年報以外は NULL。
-- - `reports.revision`: 楽観ロック用の版。作成で 1、更新のたびに +1。
-- - `report_items.tag_id`: タグ（`tags.id`）。**FK は張らない**（0111 と同じ理由。
--   banto-tags の migration が `tags` を作り直すことがあるため）。タグの削除は
--   `DisplayGroupService::delete_tag_unless_referenced` が、項目が参照していれば
--   断る（帳票の名前を並べる）。
-- - `report_items.aggregation`: 'average' | 'integral' | 'on_time'。
-- - `report_items.tail_*`: 末尾の行（最大・最小・平均・合計）に出すか（0/1）。
-- - 帳票を消すとページと項目も消える（ON DELETE CASCADE）。
CREATE TABLE reports (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL UNIQUE,
  kind TEXT NOT NULL CHECK (kind IN ('daily', 'monthly', 'yearly')),
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  title TEXT,
  stamp_labels TEXT NOT NULL DEFAULT '[]',
  fiscal_year_start_month INTEGER CHECK (
    fiscal_year_start_month IS NULL OR fiscal_year_start_month BETWEEN 1 AND 12
  ),
  revision INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE report_pages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  report_id INTEGER NOT NULL REFERENCES reports(id) ON DELETE CASCADE,
  position INTEGER NOT NULL,
  heading TEXT,
  UNIQUE (report_id, position)
);

CREATE TABLE report_items (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  page_id INTEGER NOT NULL REFERENCES report_pages(id) ON DELETE CASCADE,
  position INTEGER NOT NULL,
  tag_id INTEGER NOT NULL,
  heading TEXT,
  aggregation TEXT NOT NULL CHECK (aggregation IN ('average', 'integral', 'on_time')),
  unit TEXT,
  decimals INTEGER,
  tail_max INTEGER NOT NULL CHECK (tail_max IN (0, 1)),
  tail_min INTEGER NOT NULL CHECK (tail_min IN (0, 1)),
  tail_avg INTEGER NOT NULL CHECK (tail_avg IN (0, 1)),
  tail_sum INTEGER NOT NULL CHECK (tail_sum IN (0, 1)),
  UNIQUE (page_id, position)
);

-- タグの削除の確認（参照元の帳票を引く）。
CREATE INDEX report_items_tag_id ON report_items(tag_id);
