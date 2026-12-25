-- 履歴の口を分類キー `class` で絞るための索引（#1659）。
-- 式は `store.rs` の SQL と同じ形にする（違うと使われない。path をバインドしても使われない）。
CREATE INDEX events_class ON events (json_extract(labels, '$."class"'));
