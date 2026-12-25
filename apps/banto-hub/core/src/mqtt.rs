//! T3（docs/hub/tag-server-design.md §5.3「MQTT publish（T3）」）: 外部 MQTT
//! ブローカーへ接続する**クライアントモード**の発行機能（rumqttc）。組み込み
//! ブローカー（§10-4 の判断待ち）・MQTT 経由の書き込み（§6 で不採用決定）は
//! スコープ外。
//!
//! ```text
//! §5.3 引用:
//! - トピック: {prefix}/{connection}/{group}/{tag}（prefix 既定 banto、設定可）
//! - ペイロード: {"v": 25.4, "q": "good", "t": 1722758400100}（WebSocket と同形）
//! - 発行モード: タグ毎に on_change / interval を設定（既定 on_change、
//!   最短発行間隔でスロットル）。retain 有効
//! - QoS: 既定 1。設定で 0/1 切り替え（2 は使わない）
//! - LWT: {prefix}/$state に online/offline（birth/death）
//! - MQTT 経由の書き込み（.../set 購読）はやらない
//! ```
//!
//! ## 実装判断（このスライスでの段階化・§5.3 追記事項）
//!
//! - **タグ毎の発行モード設定は T3 では未実装**: 設計は「タグ毎に on_change /
//!   interval を設定」と書くが、per-tag 設定を持たせるには I1（`banto-tags`
//!   の `tags` テーブル）にもう1列足すスキーマ変更が要る。このスライスは
//!   REST/UI 設定（[`crate::settings::MqttSettings`]）だけで完結させる段階
//!   実装とし、**全タグ一律 on_change + `min_interval_ms` スロットル**を
//!   既定動作として先行実装する（per-tag 化はバックログ、
//!   docs/hub/tag-server-design.md §5.3 に追記した）。
//! - **削除されたタグの retain クリアはやらない**: `.../set` 相当の空
//!   ペイロード発行を catalog 削除時に打つには「消えた外部名」を追跡する
//!   仕組みが要るが、`crate::hub::TagMap` は revision ごとに丸ごと作り直す
//!   スナップショットで前世代を保持しない（`hub.rs` の doc comment参照）。
//!   古い retain が残る既知の制約として許容する — トピックが catalog の
//!   `{connection}/{group}/{tag}` から機械的に決まるので、購読側は
//!   `GET /api/v1/tags` の現行 catalog と突き合わせれば「もう存在しない
//!   トピック」を判別できる。
//! - **`mqtt.password` は平文保存**: [`crate::settings::MqttSettings`] の
//!   フィールド doc comment参照（§5.6「v1 では平文 + 閉域 LAN 前提」と同じ
//!   線引き）。
//! - **TLS 非対応**: `rumqttc` の既定 feature `use-rustls` を落として依存
//!   （workspace Cargo.toml のコメント参照）。§5.6 の「v1 は平文」前提と
//!   一致する - TLS が要る場合はリバースプロキシでの終端に委譲する設計。
//!
//! ## T15-3 → 2026-09-15 オーナー決定（#335 追補）で撤回、#362 で機構ごと撤去:
//! AllSimulation の出力抑止
//!
//! 旧仕様（T15-3、docs/hub/banto-hub-desktop-plan.md §6.3、撤去済み・経緯として
//! 保存）は「`AllSimulation`中は通常トピック（[`topic_for`]、retain=true）を
//! 抑止し、`TestOutputControl`が現在の run_id に対して有効な間だけ
//! `{prefix}/test/{run_id}/...`という別トピックへ`retain=false`で発行する」
//! というものだった（「外部出力を PLC への出力と勘違いしていた」との
//! オーナー判断で撤回）。**現在は`Running`なら`AllSimulation`中も含め常に
//! 通常トピックへ発行する** - MQTT publish は読み取り専用の外部出力であり、
//! シミュレーション中の値も他の経路（REST/WS/gRPC）と同様に無条件で
//! 配信する。テスト出力専用トピック・ペイロード（旧`test_topic_for`関数・
//! `TestOutputPayload`型・`PublishTarget::Test`列挙子）と`TestOutputControl`
//! 自体の制御プレーンは #362 で撤去済み。
//! ## タスク構成（設計 §3.4「収集に背圧をかけない」）
//!
//! [`MqttPublisher`] は [`CollectorManager`] の `tag_map`/`current_values`/
//! `subscribe_revision` を**読むだけ**の消費者で、収集エンジン側には一切
//! 書き込まない（`crate::stream` と同じ立ち位置）。1インスタンス = 2タスク:
//!
//! - **poll タスク**（[`lane::run`]）は、接続ごとに rumqttc の event loop を持つ。
//!   切断前の要求は引き継がず、保持値の削除を確認できた番号だけ eval に返す。
//! - **eval タスク**（[`run_eval_loop`]）は、収集を止めていても削除待ちを処理する。
//!   収集中は 250 ms ごとに公開中の値を比較し、非同期の送信待ちをせずキューに入れる。
//!   接続・公開対象・運転状態が変わったときは直近値の比較をリセットする。
//!
//! 削除待ちは [`retained`] の DB に残し、再接続では未確認分を空の保持値として
//! 送る。通常の値と同じ送信経路で順序を保ち、キューが満杯なら次の評価で再試行する。

mod lane;
pub(crate) mod retained;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use rumqttc::{LastWill, MqttOptions, QoS};
use serde::Serialize;
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use banto_collect::Quality;

use crate::controller::{CollectionController, CollectionState, CollectionStatus, RunMode};
use crate::hub::{quality_str, read_current, CollectorManager, Published, Route, TagEntry};
use crate::settings::MqttSettings;
use crate::value_source::value_source_for_tag;

/// 評価タイマの固定周期 - `crate::stream::EVAL_TICK_MS` と同じ値・同じ理由
/// （このモジュールの doc comment「タスク構成」参照）。
const EVAL_TICK_MS: u64 = 250;

/// `rumqttc::AsyncClient::new` の送信チャネル容量。`crate::stream` の
/// `OUTBOUND_QUEUE_CAPACITY` と同じ桁を踏襲 - タグ数が数百程度の想定
/// （設計の実績値）なら一斉発行1回分がまとめて詰まれても十分収まる。
const OUTGOING_CHANNEL_CAPACITY: usize = 256;

/// poll タスクが `EventLoop::poll` のエラー後に空ける待ち時間 -
/// 「再接続そのもの」ではなく、ブローカー不通時のタイトループ防止
/// （このモジュールの doc comment参照）。
const RECONNECT_POLL_BACKOFF_MS: u64 = 1000;

/// keep-alive 秒数。設定項目としては実装指示に無いため固定値とした
/// （実装判断: 頻繁な発行がある運用を想定し、一般的な既定値を採用）。
const KEEP_ALIVE_SECS: u64 = 30;

const STATE_TOPIC_SUFFIX: &str = "$state";
const ONLINE_PAYLOAD: &str = "online";
const OFFLINE_PAYLOAD: &str = "offline";

/// `{"v": ..., "q": ..., "t": ..., "value_source": ...}`（設計 §5.3
/// 「ペイロード...WebSocket と同形」）- `crate::stream::ValueWire`/
/// `crate::rest::ValueEntry` と同じフィールドをこのモジュール専用に持つ
/// （型を共有すると `serde` の派生機能やフィールド名の意味が3モジュールで
/// 結合してしまうため、ワイヤ形式が同じでも型は independently に定義する -
/// 各モジュールの既存の流儀を踏襲）。`value_source`は2026-09-15 オーナー
/// 追補（#335、「クライアントは value_source で判別する」契約を MQTT にも
/// 揃える）で追加した新規フィールド - 既存の購読者は無視できる追加のみ
/// （JSON の後方互換）。
#[derive(Debug, Serialize)]
struct ValuePayload {
    v: Option<f64>,
    q: &'static str,
    t: i64,
    value_source: &'static str,
}

fn qos_from_setting(qos: u8) -> QoS {
    // 設計 §5.3「QoS: 既定1。設定で0/1切り替え(2は使わない)」- 0/1以外の
    // 値が settings に紛れ込んだ場合も(REST 層で validate 済みのはずだが)
    // panic させず 0 のみ AtMostOnce・それ以外(1 は元より、想定外の2以上も)
    // は AtLeastOnce 側へ丸める(このモジュールの外の異常値でここが死ぬのは
    // 避ける - どちらに丸めても実害がないので、単純な if で足りる)。
    if qos >= 1 {
        QoS::AtLeastOnce
    } else {
        QoS::AtMostOnce
    }
}

/// 設計 §5.3「トピック: {prefix}/{connection}/{group}/{tag}(外部名の . を /
/// に)」- `TagEntry` は既に `connection`/`group`/`name` を分離済みフィールド
/// として持つ（`hub.rs::build_catalog` 参照）ので、外部名の文字列を組み立てて
/// から `.` を `/` に置換するより、分離済みフィールドを直接 `/` で連結する
/// 方が単純かつ等価（タグ名に `.` が混じっていても壊れない - 判断の記録）。
fn topic_for(prefix: &str, entry: &TagEntry) -> String {
    format!(
        "{prefix}/{}/{}/{}",
        entry.connection, entry.group, entry.name
    )
}

fn valid_topic(topic: &str) -> bool {
    !topic.is_empty() && topic.len() <= u16::MAX as usize && !topic.contains(['#', '+', '\0'])
}

fn state_topic(prefix: &str) -> String {
    format!("{prefix}/{STATE_TOPIC_SUFFIX}")
}

/// 発行先トピック情報をまとめる（このモジュールの doc comment「T15-3 →
/// 2026-09-15 オーナー決定」節参照）。旧`Test`列挙子（テスト出力専用
/// トピック・`retain=false`・`TestOutputPayload`）は撤去済み - `Running`
/// なら常にこの1種類（通常トピック・retain=true・`ValuePayload`）だけを
/// 使う。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct PublishTarget;

impl PublishTarget {
    fn topic(&self, prefix: &str, entry: &TagEntry) -> String {
        topic_for(prefix, entry)
    }

    fn payload_bytes(
        &self,
        value: Option<f64>,
        quality: Quality,
        ts_ms: i64,
        value_source: &'static str,
    ) -> Vec<u8> {
        serde_json::to_vec(&ValuePayload {
            v: value,
            q: quality_str(quality),
            t: ts_ms,
            value_source,
        })
        .expect("ValuePayload は常にシリアライズ可能")
    }
}

/// 現在の[`CollectionStatus`]から、いま発行すべき[`PublishTarget`]を決める
/// （このモジュールの doc comment「T15-3 → 2026-09-15 オーナー決定」節
/// 参照）。`Stopped`/`Starting`/`Stopping`/`Faulted`はいずれも`None`
/// （発行しない）。`Running`なら`mode`（`Configured`/`AllSimulation`）を
/// 問わず常に`Some`（2026-09-15 オーナー決定: 外部への読み取り出力は
/// シミュレーションでゲートしない）。
fn eval_target(status: &CollectionStatus) -> Option<PublishTarget> {
    (status.state == CollectionState::Running).then_some(PublishTarget)
}

/// [`eval_target`]の`runtime_rx`有無の分岐をまとめる - コントローラを
/// 注入していない互換パス（`MqttPublisher::new`、レガシー呼び出し元・
/// 一部テスト）は常に`Running`+`Configured`を仮定する（このモジュールの
/// doc comment「タスク構成」参照。`eval_target`に渡せば常に`Some`になる、
/// という従来の`current_target`の判断と同値）。`crate::value_source`の
/// `value_source_for_tag`が使う `CollectionStatus` はこの関数が返すものと
/// 同一- 呼び出し元（[`run_eval_loop`]）は1 tick / 1 イベントにつき1回だけ
/// ここを呼び、その tick 内の[`eval_target`]判定と全タグの payload 算出の
/// 両方へ使い回す（タグごとに取り直さない）。接続単位の simulation は
/// `TagEntry::simulation`側で判定されるため、`runtime_rx`が無いときの
/// `Configured`固定でも connection-level simulation の
/// `value_source: "simulation"`判定は正しく機能する - `AllSimulation`相当の
/// グローバル上書きだけがこの互換パスでは表現できない。
fn current_status(runtime_rx: Option<&watch::Receiver<CollectionStatus>>) -> CollectionStatus {
    match runtime_rx {
        Some(receiver) => receiver.borrow().clone(),
        None => CollectionStatus {
            state: CollectionState::Running,
            mode: RunMode::Configured,
            run_id: None,
            last_error: None,
            configured_revision: 0,
            running_revision: 0,
        },
    }
}

/// eval タスクが on_change の diff とスロットルを判定するための、タグ1本
/// 分の直近発行状態（`crate::stream::Subscription::last`と同種の目的）。
#[derive(Debug, Clone)]
struct PublishedState {
    value: Option<f64>,
    quality: Quality,
    published_at_ms: i64,
}

/// 実行中の1インスタンス分のタスクハンドル。[`MqttPublisher::stop`]（また
/// は再適用時の `apply` 内部）で両方 `abort` する - `Collector`の `stop`の
/// ような grace 待ちはしない(§5.3 は明示的な切断手順を要求しておらず、
/// abort による通知未達切断は LWT の `offline` がそのまま意味を持つ)。
struct RunningPublisher {
    poll_task: JoinHandle<()>,
    eval_task: JoinHandle<()>,
}

/// [`CollectorManager`]と同型の「restart 可能なマネージャ」（設計実装指示:
/// 「`MqttPublisher` は restart 可能なマネージャ構造...`CollectorManager.
/// rebuild` と同じ『古いタスクを止めて新しいタスク』パターン」）。
///
/// `bin/banto-hub.rs`が起動時に1個構築し、`crate::rest`の
/// `PUT /api/mqtt-settings` ハンドラが設定保存の直後に
/// [`MqttPublisher::apply`]を呼んで即時適用する（`enabled=false`なら
/// 何も起動しない停止状態のまま）。
pub struct MqttPublisher {
    manager: Arc<CollectorManager>,
    controller: Option<Arc<CollectionController>>,
    connected_tx: watch::Sender<bool>,
    running: AsyncMutex<Option<RunningPublisher>>,
}

impl MqttPublisher {
    /// 停止状態で構築する - 呼び出し側が続けて
    /// [`MqttPublisher::apply`]`(&settings)`を呼ぶまで何もしない
    /// （`bin/banto-hub.rs`は起動直後に settings から読んだ設定を渡す）。
    pub fn new(manager: Arc<CollectorManager>) -> Self {
        let (connected_tx, _rx) = watch::channel(false);
        Self {
            manager,
            controller: None,
            connected_tx,
            running: AsyncMutex::new(None),
        }
    }

    /// Construct the production publisher with the lifecycle watch. Full
    /// catalog publication is then driven by a Running transition, not by a
    /// stopped catalog commit.
    pub fn new_with_controller(
        manager: Arc<CollectorManager>,
        controller: Arc<CollectionController>,
    ) -> Self {
        let mut publisher = Self::new(manager);
        publisher.controller = Some(controller);
        publisher
    }

    /// `/api/v1/status`の`mqtt.connected`（`crate::rest::v1_status`参照）。
    /// `watch::Sender::borrow`は受信側を必要としない（`watch::channel`が
    /// 返す初期 `Receiver`は誰も保持しないため - `Self::new`参照。
    /// `subscribe()`ではなく`borrow()`を使うのは、`send`ではなく
    /// `send_replace`を使うのと同じ理由: 送信側自身が「今の値」を読むのに
    /// 受信側の生死を条件にする必要がない）。
    pub fn connected(&self) -> bool {
        *self.connected_tx.borrow()
    }

    pub(crate) async fn running(&self) -> bool {
        self.running
            .lock()
            .await
            .as_ref()
            .is_some_and(|p| !p.poll_task.is_finished() && !p.eval_task.is_finished())
    }

    /// 現在の設定を即時反映する: 実行中インスタンスがあれば止め、
    /// `settings.enabled`なら新しい設定で起動し直す
    /// （`CollectorManager::apply_run`と同じ「古いタスクを止めて新しいタスク」
    /// パターン、実装指示どおり）。`bin/banto-hub.rs`の起動シーケンスと
    /// `PUT /api/mqtt-settings`の両方から呼ばれる。
    pub async fn apply(&self, settings: &MqttSettings) {
        let mut guard = self.running.lock().await;
        Self::stop_locked(&mut guard, &self.connected_tx).await;
        if settings.enabled {
            *guard = Some(self.spawn(settings.clone()));
        }
    }

    /// プロセス終了時の停止（`bin/banto-hub.rs`のシャットダウン配線）。
    pub async fn shutdown(&self) {
        let mut guard = self.running.lock().await;
        Self::stop_locked(&mut guard, &self.connected_tx).await;
    }

    async fn stop_locked(guard: &mut Option<RunningPublisher>, connected_tx: &watch::Sender<bool>) {
        if let Some(running) = guard.take() {
            running.poll_task.abort();
            running.eval_task.abort();
            // 次の設定で接続する前に古い送信を止め、宛先が同じ場合の順序を守る。
            let _ = running.eval_task.await;
            let _ = running.poll_task.await;
        }
        // 起動していなかった場合も含め、停止後は必ず false - `apply`が
        // enabled=false で呼ばれた場合の「即座に disabled 表示になる」を
        // 保証する。`send`ではなく`send_replace`を使う理由: `Self::new`が
        // 作る `watch::channel`の初期 `Receiver`は誰も保持しない（購読者は
        // `Self::connected`が呼ばれる度に使い捨てで作る設計）ため、
        // `send`は「受信側が1人もいない」場合 `Err`を返し**値を更新しない**
        // （`tokio::sync::watch::Sender::send`の仕様 - 実機で確認済みの
        // ハマりどころ）。`send_replace`は受信側の有無に関わらず必ず値を
        // 更新する。
        connected_tx.send_replace(false);
    }

    fn spawn(&self, settings: MqttSettings) -> RunningPublisher {
        let mut options = MqttOptions::new(
            settings.client_id.clone(),
            settings.host.clone(),
            settings.port,
        );
        options.set_keep_alive(Duration::from_secs(KEEP_ALIVE_SECS));
        options.set_clean_session(true);
        if let Some(username) = settings.username.clone() {
            options.set_credentials(username, settings.password.clone().unwrap_or_default());
        }

        let qos = qos_from_setting(settings.qos);
        let will_topic = state_topic(&settings.prefix);
        // 設計 §5.3「LWT: {prefix}/$state に retain で online(接続時発行)/
        // offline(Last Will)」。
        options.set_last_will(LastWill::new(will_topic, OFFLINE_PAYLOAD, qos, true));

        let (lane_tx, lane_rx) = watch::channel(None);
        let (ack_tx, ack_rx) = mpsc::channel(OUTGOING_CHANNEL_CAPACITY);

        let poll_task = tokio::spawn(lane::run(
            options,
            self.connected_tx.clone(),
            lane_tx,
            state_topic(&settings.prefix),
            qos,
            ack_tx,
        ));

        let eval_task = tokio::spawn(run_eval_loop(
            self.manager.clone(),
            self.controller.clone(),
            retained::Destination::from(&settings),
            qos,
            settings.min_interval_ms,
            lane_rx,
            ack_rx,
        ));

        RunningPublisher {
            poll_task,
            eval_task,
        }
    }
}

/// PUBACK が送信順と違っても、全件の再読込み・詰め直しなしで確認分だけ外す。
/// 旧版では名前に / が使えたため、異なるグループの削除が同じトピックを
/// 指し得る。最後の確認まで新しい値の発行を待つ。
struct Pending {
    by_id: BTreeMap<i64, String>,
    blocked: HashMap<String, usize>,
}

impl Pending {
    fn new(rows: Vec<(i64, String)>) -> Self {
        let mut blocked = HashMap::new();
        for (_, topic) in &rows {
            *blocked.entry(topic.clone()).or_default() += 1;
        }
        Self {
            by_id: rows.into_iter().collect(),
            blocked,
        }
    }

    fn remove(&mut self, id: i64) {
        let Some(topic) = self.by_id.remove(&id) else {
            return; // 切替前の確認、または同じ番号の再送分。
        };
        let count = self.blocked.get_mut(&topic).expect("pending MQTT topic");
        *count -= 1;
        if *count == 0 {
            self.blocked.remove(&topic);
        }
    }
}

#[derive(Default)]
struct Evaluation {
    revision: Option<u64>,
    target: Option<PublishTarget>,
    registered: bool,
    pending: Option<Pending>,
    next_index: usize,
    last: HashMap<String, PublishedState>,
}

impl Evaluation {
    async fn acknowledge(
        &mut self,
        pool: &sqlx::SqlitePool,
        ids: &[i64],
    ) -> Result<(), banto_core::BantoError> {
        retained::acknowledge(pool, ids).await?;
        if let Some(pending) = &mut self.pending {
            for &id in ids {
                pending.remove(id);
            }
        }
        Ok(())
    }

    fn refresh(&mut self, catalog: &Published, target: Option<PublishTarget>) {
        if self.revision != Some(catalog.revision()) || self.target != target {
            *self = Self {
                revision: Some(catalog.revision()),
                target,
                ..Self::default()
            };
        }
    }
}

/// 公開範囲・収集の状態・MQTT 接続は独立して変わる。削除待ちは収集が停止中でも処理する。
#[allow(clippy::too_many_arguments)]
async fn run_eval_loop(
    manager: Arc<CollectorManager>,
    controller: Option<Arc<CollectionController>>,
    destination: retained::Destination,
    qos: QoS,
    min_interval_ms: i64,
    mut lane_rx: watch::Receiver<Option<Arc<lane::Lane>>>,
    mut acknowledgments: mpsc::Receiver<lane::Acknowledged>,
) {
    let mut revision_rx = manager.subscribe_revision();
    let mut runtime_rx = controller.map(|controller| controller.subscribe_status());
    let mut tick = tokio::time::interval(Duration::from_millis(EVAL_TICK_MS));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let pool = manager.pool();
    let mut eval = Evaluation::default();
    let mut batch = Vec::with_capacity(OUTGOING_CHANNEL_CAPACITY);
    let mut active_lane: Option<Arc<lane::Lane>> = None;

    loop {
        tokio::select! {
            _ = tick.tick() => {}
            changed = revision_rx.changed() => {
                if changed.is_err() { break; }
            }
            changed = async {
                match runtime_rx.as_mut() {
                    Some(receiver) => receiver.changed().await,
                    None => std::future::pending().await,
                }
            } => {
                if changed.is_err() { break; }
            }
            changed = lane_rx.changed() => {
                if changed.is_err() { break; }
            }
            count = acknowledgments.recv_many(&mut batch, OUTGOING_CHANNEL_CAPACITY) => {
                if count == 0 { break; }
                let ids: Vec<_> = batch.iter().map(|item| item.deletion_id).collect();
                if let Err(err) = eval.acknowledge(&pool, &ids).await {
                    eprintln!("banto-hub: MQTT 保持値の削除確認を保存できません: {err}");
                }
                // 保存失敗時も送信中の印は外す。削除待ちは残っているので再送できる。
                for item in batch.drain(..) {
                    item.lane.complete(item.deletion_id);
                }
            }
        }

        let Some(lane) = lane_rx.borrow().clone() else {
            active_lane = None;
            continue;
        };
        if active_lane
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, &lane))
        {
            active_lane = Some(lane.clone());
            eval = Evaluation::default();
        }
        let status = current_status(runtime_rx.as_ref());
        let target = eval_target(&status);
        let mut catalog = manager.published(Route::Mqtt);
        eval.refresh(&catalog, target);
        if eval.pending.is_none() {
            // DB の削除待ちと catalog は同じ切替点から読む。切替処理は DB を
            // commit してから catalog を差し替える。どちらか片方だけを見ない。
            let _update = manager.lock_publication_update().await;
            if manager.bundle_pending() {
                continue;
            }
            catalog = manager.published(Route::Mqtt);
            eval.refresh(&catalog, target);
            let prepare = (target.is_some() && !eval.registered).then(|| catalog.as_map());
            match retained::dispatch_plan(&pool, &destination, prepare).await {
                Ok(pending) => {
                    eval.pending = Some(Pending::new(pending));
                    eval.registered |= prepare.is_some();
                }
                Err(err) => {
                    eprintln!("banto-hub: MQTT 保持値の発行準備に失敗しました: {err}");
                    continue;
                }
            }
        }

        let pending = eval.pending.as_ref().expect("MQTT dispatch plan");
        for (&id, topic) in &pending.by_id {
            let submitted = manager.if_publication_current(catalog.revision(), || {
                lane.submit(topic.clone(), QoS::AtLeastOnce, Vec::new(), Some(id))
            });
            if matches!(submitted, None | Some(lane::Submitted::Unavailable)) {
                break;
            }
        }
        let Some(target) = target else {
            continue;
        };
        publish_changed(
            &manager,
            &lane,
            target,
            &status,
            &destination.prefix,
            qos,
            min_interval_ms,
            &catalog,
            &pending.blocked,
            &mut eval.last,
            &mut eval.next_index,
        );
    }
}

/// diff とスロットルを確認し、現行版の要求だけを詰める。送信キューの空き待ちで
/// 止まらないように、満杯時は次回の評価を未送信の位置から再開する。
#[allow(clippy::too_many_arguments)]
fn publish_changed(
    manager: &CollectorManager,
    lane: &lane::Lane,
    target: PublishTarget,
    runtime: &CollectionStatus,
    prefix: &str,
    qos: QoS,
    min_interval_ms: i64,
    catalog: &Published,
    blocked: &HashMap<String, usize>,
    last: &mut HashMap<String, PublishedState>,
    next_index: &mut usize,
) {
    let computed = manager.computed_engine();
    let now_ms = manager.clock().now_ms();
    let current = manager.current_values();
    let server_store = manager.server_store();
    let start = *next_index;
    let entries = catalog
        .iter()
        .enumerate()
        .skip(start)
        .chain(catalog.iter().enumerate().take(start));
    for (index, entry) in entries {
        let topic = target.topic(prefix, entry);
        if blocked.contains_key(topic.as_str()) {
            continue;
        }
        let (value, quality, ts_ms) = read_current(entry, current.as_ref(), &server_store, now_ms);
        if let Some(previous) = last.get(entry.external_name.as_str()) {
            let changed = previous.value != value || previous.quality != quality;
            if !changed || now_ms.saturating_sub(previous.published_at_ms) < min_interval_ms {
                continue;
            }
        }
        let source = value_source_for_tag(entry, runtime, catalog.as_map(), &computed);
        let payload = target.payload_bytes(value, quality, ts_ms, source);
        match manager.if_publication_current(catalog.revision(), || {
            lane.submit(topic, qos, payload, None)
        }) {
            Some(lane::Submitted::SentToQueue) => {
                last.insert(
                    entry.external_name.clone(),
                    PublishedState {
                        value,
                        quality,
                        published_at_ms: now_ms,
                    },
                );
            }
            Some(lane::Submitted::InvalidTopic) => {}
            _ => {
                *next_index = index;
                return;
            }
        }
    }
    *next_index = 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::RunMode;

    #[tokio::test]
    async fn pubacks_advance_the_cached_plan_only_after_persistence() {
        let pool = crate::db::migrate_memory().await.unwrap();
        let dest = retained::Destination::from(&MqttSettings::default());
        // 最初の 2 行は、所有者が違う同じトピック。3 行目は再公開で番号が変わった想定。
        sqlx::query(
            "INSERT INTO hub_mqtt_retained_topics (id, host, port, prefix, topic, group_id, pending_since)
             SELECT value, ?, ?, ?, CASE WHEN value <= 2 THEN 'shared' ELSE 'new' END, value, 'now'
             FROM json_each('[1,2,4]')",
        )
        .bind(&dest.host)
        .bind(dest.port)
        .bind(&dest.prefix)
        .execute(&pool)
        .await
        .unwrap();
        let plan = retained::dispatch_plan(&pool, &dest, None).await.unwrap();
        let mut eval = Evaluation {
            pending: Some(Pending::new(plan)),
            ..Evaluation::default()
        };

        // 順不同・重複・以前の番号の ACK が混ざっても再読込みを要求しない。
        eval.acknowledge(&pool, &[2, 2, 3]).await.unwrap();
        let pending = eval.pending.as_ref().unwrap();
        assert_eq!(pending.by_id.keys().copied().collect::<Vec<_>>(), [1, 4]);
        assert_eq!(pending.blocked["shared"], 1);
        assert_eq!(pending.blocked["new"], 1);

        // 確認の保存に失敗したら、同じ計画で再送する。先に通常値を送らない。
        sqlx::query(
            "CREATE TRIGGER reject_ack BEFORE DELETE ON hub_mqtt_retained_topics
             WHEN OLD.id = 4 BEGIN SELECT RAISE(ABORT, 'ack failure'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(eval.acknowledge(&pool, &[1, 4]).await.is_err());
        let pending = eval.pending.as_ref().unwrap();
        assert_eq!(pending.blocked.len(), 2);
        assert_eq!(
            retained::dispatch_plan(&pool, &dest, None).await.unwrap(),
            pending.by_id.clone().into_iter().collect::<Vec<_>>()
        );
        sqlx::query("DROP TRIGGER reject_ack")
            .execute(&pool)
            .await
            .unwrap();
        eval.acknowledge(&pool, &[4, 1]).await.unwrap();
        let pending = eval.pending.as_ref().unwrap();
        assert!(pending.by_id.is_empty());
        assert!(pending.blocked.is_empty());
        assert!(retained::dispatch_plan(&pool, &dest, None)
            .await
            .unwrap()
            .is_empty());
    }

    #[test]
    fn topic_for_joins_connection_group_name_with_prefix() {
        let entry = TagEntry {
            external_name: "line1.fast.temp01".to_string(),
            tag_key: "tag:1".to_string(),
            ids: (1, 2, 3),
            connection: "line1".to_string(),
            group: "fast".to_string(),
            name: "temp01".to_string(),
            address: "40001".to_string(),
            data_type: "i16".to_string(),
            unit: None,
            decimals: 0,
            period_ms: 100,
            enabled: true,
            writable: false,
            tag_kind: "plc".to_string(),
            expression: None,
            retain: false,
            simulation: false,
            push: false,
            comment: String::new(),
            scaling: None,
            raw_device_value: false,
            heartbeat: false,
            protocol: "slmp".to_string(),
        };
        assert_eq!(topic_for("banto", &entry), "banto/line1/fast/temp01");
    }

    #[test]
    fn state_topic_appends_dollar_state() {
        assert_eq!(state_topic("banto"), "banto/$state");
        assert_eq!(state_topic("factory1"), "factory1/$state");
    }

    /// 2026-09-15 オーナー決定: payload に`simulation`/`run_id`が混入する
    /// 経路はもう無い（旧`Test`列挙子・`TestOutputPayload`は撤去済み）。
    /// 代わりに`value_source`（同オーナー追補、「クライアントは
    /// value_source で判別する」契約を MQTT にも揃える）がそのまま乗る。
    #[test]
    fn publish_target_payload_carries_value_source_and_no_simulation_fields() {
        let bytes = PublishTarget.payload_bytes(Some(1.5), Quality::Good, 1000, "simulation");
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["v"], 1.5);
        assert_eq!(json["q"], "good");
        assert_eq!(json["value_source"], "simulation");
        assert!(json.get("simulation").is_none());
        assert!(json.get("run_id").is_none());
    }

    /// 2026-09-15 オーナー決定（#335 追補、「外部出力を PLC への出力と
    /// 勘違いしていた」）: 以前ここにあった「`Running`+`AllSimulation`は
    /// テスト出力機構が非アクティブなら発行しない」という抑止（旧 PR #95
    /// 挙動、T15-3）は撤去した - `Running`なら`AllSimulation`中も常に
    /// 発行する。
    #[test]
    fn eval_target_all_simulation_running_is_some() {
        let status = CollectionStatus {
            state: CollectionState::Running,
            mode: RunMode::AllSimulation,
            run_id: Some(9),
            last_error: None,
            configured_revision: 1,
            running_revision: 1,
        };
        assert_eq!(eval_target(&status), Some(PublishTarget));
    }

    #[test]
    fn eval_target_configured_running_is_always_some() {
        let status = CollectionStatus {
            state: CollectionState::Running,
            mode: RunMode::Configured,
            run_id: Some(1),
            last_error: None,
            configured_revision: 1,
            running_revision: 1,
        };
        assert_eq!(eval_target(&status), Some(PublishTarget));
    }

    #[test]
    fn eval_target_stopped_is_always_none() {
        let status = CollectionStatus {
            state: CollectionState::Stopped,
            mode: RunMode::AllSimulation,
            run_id: None,
            last_error: None,
            configured_revision: 1,
            running_revision: 1,
        };
        assert_eq!(eval_target(&status), None);
    }

    #[test]
    fn qos_from_setting_maps_0_and_1_only() {
        assert_eq!(qos_from_setting(0), QoS::AtMostOnce);
        assert_eq!(qos_from_setting(1), QoS::AtLeastOnce);
        // 2(ExactlyOnce)は設計上使わない設定 - REST 層で拒否されるはずだが、
        // ここでは(0以外は全て AtLeastOnce へ丸める実装なので)panic せず
        // AtLeastOnce になることだけ確認する。
        assert_eq!(qos_from_setting(2), QoS::AtLeastOnce);
    }

    #[tokio::test]
    async fn a_new_publisher_starts_disconnected_and_apply_with_disabled_settings_stays_disconnected(
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let sessions = Arc::new(crate::broker_glue::HubSessions::new(
            banto_broker::BackoffConfig::default(),
            crate::test_support::test_drivers(),
        ));
        let sim_registry = Arc::new(crate::broker_glue::BrokerSimRegistry::new());
        let computed = Arc::new(crate::computed::ComputedEngine::new(Arc::new(
            crate::computed::ServerTagStore::new(),
        )));
        let manager = Arc::new(CollectorManager::new(
            pool,
            dir.path().join("data"),
            Arc::new(banto_tstore::SystemClock),
            banto_collect::CollectorOptions::default(),
            sessions,
            sim_registry,
            computed,
        ));
        let publisher = MqttPublisher::new(manager);
        assert!(!publisher.connected());

        publisher.apply(&MqttSettings::default()).await;
        assert!(!publisher.connected());

        publisher.shutdown().await;
        assert!(!publisher.connected());
    }
}
