-- グループの書込みの許可（docs/simple-tag-setup-design.md §4.4）の移行が済んだ印。
-- 許可の値はドライバに番地の種類を尋ねて決めるので、SQL ではなく起動時の処理
-- （`crate::write_permission::migration`）が決め、同じ取引でこの行を入れる。
-- 行があれば二度と決め直さない（更新の後に変えた許可を、再起動で戻さないため）。
CREATE TABLE hub_group_write_permission_migration (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    completed_at TEXT NOT NULL DEFAULT (datetime('now'))
);
