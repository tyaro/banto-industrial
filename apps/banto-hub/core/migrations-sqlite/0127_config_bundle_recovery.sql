-- 保存と同時に記録し、全体を反映して保存版を再照合するまで消さない。
CREATE TABLE hub_config_bundle_pending (
    id INTEGER PRIMARY KEY CHECK(id=1),
    bundle TEXT NOT NULL,
    revision TEXT NOT NULL,
    applied_revision TEXT,
    declaration TEXT NOT NULL,
    saved_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

-- 是正前の宣言・保存済みの公開項目・管理範囲と、最後に確認できた反映版。
-- 同じ内容の失敗を繰り返した場合も履歴を残す。
CREATE TABLE hub_config_bundle_backups (
    id INTEGER PRIMARY KEY,
    bundle TEXT NOT NULL,
    revision TEXT NOT NULL,
    applied_revision TEXT,
    saved_at TEXT NOT NULL,
    declaration TEXT NOT NULL,
    configuration TEXT NOT NULL,
    owners TEXT NOT NULL,
    reason TEXT NOT NULL,
    archived_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
