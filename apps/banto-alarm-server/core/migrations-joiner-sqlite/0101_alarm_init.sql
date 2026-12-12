-- 警報サーバーの SQLite の骨（docs/alarm-server/alarm-server-design.md §7.1、#1439 P2）。
-- 時刻はすべて UNIX エポックからのミリ秒（INTEGER）。
-- P2 で読み書きするのは `history` と `sessions`、P3a で `condition_states` と `events`
-- （同じトランザクションで書く）。`applied_definitions` の書き込みは P5（適用済みの定義）。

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

-- condition の最後の状態: condition ごとの §4.1 の値。`state` は `banto_alarm::LastState` の
-- serde の JSON（camelCase。例 {"active":true,"occurrence":"…","recurrence":1,"acked":false,
-- "unavailable":null,"orderKey":{"generation":3,"seq":12},"occurredAtMs":…}）。待ちと判定に
-- 使った値は持たない（復元の後は初期値待ちから）。再起動の後はここから復元する（P3a）。
CREATE TABLE condition_states (
    hub_id TEXT NOT NULL,
    alarm_id TEXT NOT NULL,
    state TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (hub_id, alarm_id)
);

-- イベント: 通番・重複を除ける id（UUID v7）・時刻（壁時計・観測の時刻）・発生元・種類・
-- 警報の id・回（occurrence・recurrence）・値・品質・人（書き込みは P3a、読み出しは P4）。
-- 通番は AUTOINCREMENT（消した番号を使い回さない。保持の削除の後も古い順の追いつきの
-- カーソルが後戻りしない）。
CREATE TABLE events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    wall_time_ms INTEGER NOT NULL,
    -- 観測の時刻: Hub の値の時刻（参考。後戻り・欠けがありうる。§3.2）。
    observed_time_ms INTEGER,
    -- 発生元: 警報サーバーの出来事は `alarmServer`（§7.2）。
    source TEXT NOT NULL,
    -- 設置の id（§7.2）。警報の id は Project（＝`hub_id`）の中でだけ一意で、
    -- `condition_states` も (hub_id, alarm_id) で持つ。接続先の Hub が変わった後も前の
    -- Hub の履歴が同じ表に残り、警報の id の無い Engine 単位の出来事（未接続など）は
    -- この列でしかどの Hub のものか分からない。NULL は Hub に結びつかない警報サーバー
    -- 自身の出来事のため（P3a では書かない）。
    hub_id TEXT,
    -- 種類: `banto_alarm::EventKind` の `kind`（occurred・returned・acked など camelCase）。
    kind TEXT NOT NULL,
    alarm_id TEXT,
    -- 回: occurrence は発報の回の UUID（v7、文字列）、recurrence は同じ回の中の再発報の
    -- 番号（§4.1。ACK は (occurrence, recurrence) で回を指す）。
    occurrence TEXT,
    recurrence INTEGER,
    -- 判定に使った値（JSON。true・1.5 など）と品質（good・stale・bad）。
    value TEXT,
    quality TEXT,
    -- 人（ACK した利用者）。
    actor TEXT,
    -- 種類ごとの残り（`EventKind` の serde の JSON。鳴らし方・限界・評価不能の理由・
    -- 終了の理由など）。列に無い値を落とさないため。
    detail TEXT NOT NULL
);
