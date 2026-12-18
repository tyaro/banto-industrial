-- #1232 段 4b。定義を削除しても残す（reports.id は AUTOINCREMENT で再利用しない）。
-- 期間はローカルの YYYY-MM-DD / YYYY-MM / YYYY。計算に使った UTC の範囲も残す。
CREATE TABLE report_finals (
  report_id INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('daily', 'monthly', 'yearly')),
  period TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision >= 1),
  definition_revision INTEGER NOT NULL CHECK (definition_revision >= 1),
  from_ms INTEGER NOT NULL,
  to_ms INTEGER NOT NULL CHECK (to_ms > from_ms),
  utc_offset_ms INTEGER NOT NULL,
  created_at_ms INTEGER NOT NULL,
  actor TEXT NOT NULL CHECK (length(trim(actor)) > 0),
  reason TEXT CHECK (reason IS NULL OR length(trim(reason)) > 0),
  automatic INTEGER NOT NULL CHECK (automatic IN (0, 1)),
  missing INTEGER NOT NULL CHECK (missing IN (0, 1)),
  xlsx_filename TEXT,
  definition_json TEXT NOT NULL,
  table_json TEXT NOT NULL,
  sources_json TEXT NOT NULL,
  CHECK (automatic = 0 OR (missing = 0 AND revision = 1)),
  CHECK (automatic = 1 OR reason IS NOT NULL),
  PRIMARY KEY (report_id, kind, period, revision)
);

-- 印と H2 の送信待ちを同じ行で持つ。送信済みも残し、発生時刻・理由は変えない。
-- 版 0 はまだ完成していない期間（7 日超過）。正の版はその完成版の「元が変わった」印。
CREATE TABLE report_final_notices (
  report_id INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('daily', 'monthly', 'yearly')),
  period TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision >= 0),
  at_ms INTEGER NOT NULL,
  message TEXT NOT NULL,
  changes_json TEXT,
  sent INTEGER NOT NULL DEFAULT 0 CHECK (sent IN (0, 1)),
  CHECK ((revision = 0) = (changes_json IS NULL)),
  PRIMARY KEY (report_id, kind, period, revision)
);
CREATE INDEX report_final_pending ON report_final_notices (sent) WHERE sent = 0;
