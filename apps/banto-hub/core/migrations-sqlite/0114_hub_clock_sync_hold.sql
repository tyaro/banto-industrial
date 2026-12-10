-- #1507 レビュー（2026-12-10 オーナー）: 時計合わせの保留の印。接続の向け先
-- （host・port・transport・serial_port・station）が変わる更新で、その接続に
-- 時計の設定（`clock_method` が `none` 以外）が残るとき、Hub が同じトランザク
-- ションで立てる（`crate::clock_sync::hold_on_target_change`、すべての接続の
-- 書き込みが通る `crate::rest::preflight_transaction` から）。保留中は定期も
-- 手動も何も送らずに `rejected`。editor が時計合わせの設定を保存する
-- （`PUT /api/plc-connections/{id}/clock-sync`）と解く。
--
-- `held_reason` が NULL = 保留なし。`held_at` は立てた時刻（UTC の RFC3339）。
-- `target_version` は向け先の版（印を立てるたびに 1 進む）。実行は送る前に、確かめた
-- 版とセッションを取った後の版が同じことを確かめ、PUT は GET で見た版
-- （`holdVersion`）が今の版と同じときだけ印を解く（古い画面からの保存で、後の
-- 切り替えの印まで解かない）。
-- 新しい列だけ（`ADD COLUMN`。CHECK を変えないので表は作り直さない）。
ALTER TABLE hub_clock_sync ADD COLUMN held_reason TEXT;
ALTER TABLE hub_clock_sync ADD COLUMN held_at TEXT;
ALTER TABLE hub_clock_sync ADD COLUMN target_version INTEGER NOT NULL DEFAULT 0;
