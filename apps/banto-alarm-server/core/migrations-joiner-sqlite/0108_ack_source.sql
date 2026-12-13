-- #1527 以前に受けた手動 ACK はすべてセッション。旧い利用者の識別子は補わない。
ALTER TABLE events ADD COLUMN actor_source TEXT CHECK (actor_source IN ('session', 'scada'));
ALTER TABLE events ADD COLUMN actor_scada_id TEXT;
ALTER TABLE events ADD COLUMN actor_terminal TEXT;
-- 失効・削除後もキーの識別子と当時の名前・prefix を残すため FK は付けない。
ALTER TABLE events ADD COLUMN actor_api_key_id INTEGER;
ALTER TABLE events ADD COLUMN actor_api_key_label TEXT;
UPDATE events SET actor_source = 'session' WHERE kind = 'acked';
