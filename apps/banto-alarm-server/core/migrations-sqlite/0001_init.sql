-- 警報サーバーの SQLite の骨（docs/alarm-server/alarm-server-design.md §7.1、#1439 P2）。
-- 時刻はすべて UNIX エポックからのミリ秒（INTEGER）。
-- P2 で実際に読み書きするのは `history` と `sessions` だけ。ほかの 3 つは §7.1 に沿って
-- 表だけを作り、中身の書き込みは P3（最後の状態・イベント）と P5（適用済みの定義）。

-- 履歴の id: 履歴（イベントの表）を作ったときに 1 度だけ決める。再起動では変わらず、
-- DB の作り直し・置き換えで変わる（§6・§7.3 の古い順の追いつきの口が「履歴の作り直し」を
-- 見分けるのに使う）。1 行だけ。
CREATE TABLE history (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    history_id TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

-- session: 起動ごとに 1 行。世代番号は単調に増える。配信（§6 の snapshot・WebSocket）
-- だけに使う。
CREATE TABLE sessions (
    generation INTEGER PRIMARY KEY CHECK (generation >= 1),
    session_id TEXT NOT NULL UNIQUE,
    started_at_ms INTEGER NOT NULL
);

-- 適用済みの定義: `hub_id` ごとの版（Project の id・revision・hash）と定義の本文、
-- 適用した人と時刻（§5。書き込みは P5）。
CREATE TABLE applied_definitions (
    hub_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    definition_hash TEXT NOT NULL,
    body TEXT NOT NULL,
    applied_by TEXT,
    applied_at_ms INTEGER NOT NULL
);

-- condition の最後の状態: condition ごとの §4.1 の値（`banto-alarm` の状態を JSON で）。
-- 再起動の後はここから復元する（書き込みは P3）。
CREATE TABLE condition_states (
    hub_id TEXT NOT NULL,
    alarm_id TEXT NOT NULL,
    state TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (hub_id, alarm_id)
);

-- イベント: 通番・重複を除ける id（UUID v7）・時刻（壁時計・観測の時刻）・発生元・種類・
-- 警報の id・回（occurrence・recurrence）・値・品質・人（書き込みは P3、読み出しは P4）。
-- 通番は AUTOINCREMENT（消した番号を使い回さない。保持の削除の後も古い順の追いつきの
-- カーソルが後戻りしない）。
CREATE TABLE events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    wall_time_ms INTEGER NOT NULL,
    observed_time_ms INTEGER,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    alarm_id TEXT,
    -- 回: occurrence は発報の回の UUID（v7、文字列）、recurrence は同じ回の中の再発報の
    -- 番号（§4.1。ACK は (occurrence, recurrence) で回を指す）。
    occurrence TEXT,
    recurrence INTEGER,
    value TEXT,
    quality TEXT,
    actor TEXT
);
