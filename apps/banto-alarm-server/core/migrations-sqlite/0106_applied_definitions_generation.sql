-- 適用の世代（#1439 P5a、設計 §6「P5a で決めたこと」、2026-12-09 オーナーのレビュー）。
-- 定義の適用で写しが変わるたびに 1 増える数（同じ版を送り直した `unchanged` では変えない）。
-- 競合を見つける `ETag` はこの数から作る（hash だけでは、同じ定義で revision だけ進めた
-- 適用や、前の版の内容に戻した適用を見分けられないため）。既にある行は 1 から始める。
ALTER TABLE applied_definitions ADD COLUMN apply_generation INTEGER NOT NULL DEFAULT 1;
