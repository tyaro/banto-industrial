-- #1628 段 2（report-day-boundary-design.md §3）。帳票の 1 日の始まり。
-- 適用開始日（ローカルの YYYY-MM-DD）から次の行の前の日まで start_minute（0 時からの分）を使う。
-- どの行よりも前の日は 00:00。date() の結果と比べ、形も暦も正しい日付だけを受ける。
CREATE TABLE report_day_starts (
  apply_from TEXT PRIMARY KEY NOT NULL CHECK (date(apply_from) IS apply_from),
  start_minute INTEGER NOT NULL
    CHECK (typeof(start_minute) = 'integer' AND start_minute BETWEEN 0 AND 1439),
  changed_by TEXT NOT NULL CHECK (length(trim(changed_by)) > 0),
  changed_at_ms INTEGER NOT NULL
);

-- 設定全体の版。変えるたびに 1 増やし、完成版の保存のときに計算中の変更を見つける。
CREATE TABLE report_day_start_version (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  version INTEGER NOT NULL CHECK (version >= 0)
);
INSERT INTO report_day_start_version (id, version) VALUES (1, 0);
