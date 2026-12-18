-- #1232 段5。完成版自体が永続キュー。出力前は既存版も含めて xlsx_filename が NULL。
ALTER TABLE report_finals ADD COLUMN xlsx_error TEXT;
ALTER TABLE report_finals ADD COLUMN xlsx_retry_at INTEGER NOT NULL DEFAULT 0;

CREATE INDEX report_xlsx_pending ON report_finals(xlsx_retry_at, created_at_ms)
    WHERE xlsx_filename IS NULL;
CREATE INDEX report_xlsx_names ON report_finals(xlsx_filename COLLATE NOCASE)
    WHERE xlsx_filename IS NOT NULL;
