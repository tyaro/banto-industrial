-- NULL は保持値を送った可能性のあるトピック。非 NULL は削除待ち。
-- 番号は再利用しない。公開に戻した後の古い PUBACK で、新しい削除待ちを消さないため。
-- グループやタグを消しても削除待ちは消さない。
CREATE TABLE hub_mqtt_retained_topics (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    host TEXT NOT NULL,
    port INTEGER NOT NULL,
    prefix TEXT NOT NULL,
    topic TEXT NOT NULL,
    group_id INTEGER NOT NULL,
    pending_since TEXT,
    UNIQUE (host, port, prefix, topic, group_id)
);
CREATE INDEX hub_mqtt_retained_pending_target
    ON hub_mqtt_retained_topics(host, port, id) WHERE pending_since IS NOT NULL;
CREATE INDEX hub_mqtt_retained_pending_group
    ON hub_mqtt_retained_topics(group_id) WHERE pending_since IS NOT NULL;
