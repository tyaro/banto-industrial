-- 0127 の反映待ちが残る DB は起動時の移行前検査で拒否する。
-- 列を省略した行には現在版を推定せず、未識別として更新を拒否する。
ALTER TABLE hub_config_bundle_pending ADD COLUMN hub_version TEXT NOT NULL DEFAULT '0127 の旧ビルド';
