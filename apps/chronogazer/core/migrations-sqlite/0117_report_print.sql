-- #1232 段6。設定のない帳票は印刷しない。定義削除後も送信履歴は残す。
CREATE TABLE report_print_settings (
    report_id INTEGER PRIMARY KEY REFERENCES reports(id) ON DELETE CASCADE,
    printer TEXT NOT NULL
);
CREATE TABLE report_print_jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    report_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    period TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision = 1),
    printer TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued','processing','submitted','failed','cancelled')),
    updated_at_ms INTEGER NOT NULL,
    token_digest BLOB,
    CHECK ((state = 'processing') = (token_digest IS NOT NULL)),
    UNIQUE (report_id,kind,period,revision),
    FOREIGN KEY (report_id,kind,period,revision)
        REFERENCES report_finals(report_id,kind,period,revision)
);
CREATE INDEX report_print_pending ON report_print_jobs(printer,id) WHERE state='queued';
CREATE INDEX report_print_recent ON report_print_jobs(updated_at_ms DESC,id DESC);
