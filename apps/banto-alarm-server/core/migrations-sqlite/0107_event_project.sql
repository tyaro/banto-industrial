-- イベントが属する Project（#1439 P5b、設計 §6「P5b で決めたこと」、2026-12-09 オーナーのレビュー）。
--
-- 警報の id は Project の中でだけ一意で、別の Project への引き継ぎ（`projectTakenOver`）の
-- 後は同じ id でも別の警報になる。警報ごとの履歴（`alarm_id` で絞る）や期間・ページングで
-- 引き継ぎのイベントが外れても、各イベントだけで所属を判定できるよう、書く時点の所属を持つ。
--
-- `project_id`: そのイベントが属する Project の id（適用前・所属なしは NULL）。
-- `project_revision`: そのイベントが起きたときに判定していた定義の revision（同上）。
-- この列を足す前の行は NULL のまま＝所属不明で、今の Project で埋めない（引き継ぎの前の
-- イベントを今の Project のものと見誤らないため）。
ALTER TABLE events ADD COLUMN project_id TEXT;
ALTER TABLE events ADD COLUMN project_revision INTEGER;
