-- キー本体はバックアップ対象の SQLite に保存しない。
CREATE TABLE alarm_feed (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    enabled INTEGER NOT NULL CHECK (enabled IN (0,1)),
    producer TEXT NOT NULL,
    base_url TEXT NOT NULL,
    ca_pem TEXT NOT NULL,
    key_digest TEXT NOT NULL
);
