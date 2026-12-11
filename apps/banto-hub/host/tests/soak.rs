//! T5-4（docs/archive/t5-handoff.md §3「ソークテスト」・docs/hub/tag-server-design.md
//! §8「配布・運用」）: 収集 + WebSocket 購読 + MQTT 発行を**同時に**維持した
//! 連続稼働試験。出荷条件のそもそもの一次ソースは
//! docs/chronogazer/recorder-requirements.md §4「非機能要件」の
//! 「模擬 PLC 相手に 72 時間連続収集、欠測ゼロ（意図的断線区間を除く）・
//! メモリ増加なし」（ChronoGazer 向けに定義されたもの）。tag-server-design.md
//! §8 はこれを banto-hub 向けに拡張し、「収集 24/365 + 外部クライアント購読を
//! 維持した状態での連続稼働試験（banto-collect の 72h ソーク雛形を流用）」と
//! している。
//!
//! ## 雛形との関係
//!
//! `crates/banto-collect/tests/integration.rs` の
//! `mini_soak_100ms_three_groups_row_counts_within_tolerance`（通常 CI で毎回
//! 走る短時間版）/ `long_soak_sixty_seconds`（`#[ignore]`、将来の 72h
//! リリースゲートの種）と同じ設計思想を踏襲する:
//!
//! - 通常の `cargo test` では短時間版（[`mini_soak_collect_ws_mqtt_stay_alive`]）
//!   だけが走る。
//! - 長時間版（[`long_soak_collect_ws_mqtt_stay_alive`]）は `#[ignore]` 付き。
//!   `cargo test -p banto-hub-host --test soak -- --ignored` で明示実行する。
//!   既定の実行時間は 60 秒（このセッションで実際に動作確認できる長さ） -
//!   `SOAK_DURATION_SECS` 環境変数で上書きできる。**本番の 72h ソーク**は
//!   `SOAK_DURATION_SECS=259200`（72*3600）を指定して明示実行する
//!   （手順は docs/hub/banto-hub-operations.md「72h 出荷判定ソークテスト」節に
//!   も記載 - オーナーが出荷判定として別途実施する。72h 通しの実行自体は
//!   このタスクのスコープ外）。
//! - タイミングの許容範囲は banto-collect の雛形と同じく緩め: CI が詰まって
//!   ティックを取りこぼすことはあっても、バーストで余分に受信することは
//!   ない設計（`MissedTickBehavior::Skip`/`Delay`）なので、下限だけを
//!   チェックする。
//!
//! ## banto-collect との違い: 3経路を同時に維持する
//!
//! banto-collect の雛形は収集エンジン単体（tstore への行数）しか見ていない。
//! banto-hub は PLC 収集に加えて WebSocket 購読（`crate::stream`）と MQTT
//! publish（`crate::mqtt`）を常時起動したまま、3経路それぞれで「値が来続けて
//! いる」ことを検証する必要がある（設計 §8「収集 + 外部クライアント購読を
//! 維持」・実装指示「収集 + WebSocket 購読 + MQTT 発行を維持した連続稼働」）。
//!
//! - **収集**: `manager.shutdown()`（flush 相当）後に tstore ファイルを直接
//!   読んで行数を数える（`crates/banto-collect/tests/integration.rs` の
//!   `read_single_group_rows`と同じ手法）。ただし tstore は**ローカル日付で
//!   ファイルを切り替える**ので、走行が日付をまたぐと（72h なら 4 ファイル）
//!   データファイルは複数になる。[`read_all_group_rows`]が全ファイルを読んで
//!   時刻順に連結する（#343。以前は「ファイルは 1 個」と assert しており、
//!   72h 走行が日付をまたいだ時点で判定に到達する前に panic していた）。
//! - **WebSocket**: `mode: "interval"`・`interval_ms: 250`
//!   （`crate::subscribe_core::EVAL_TICK_MS`の下限クランプそのもの、
//!   `tests/stream.rs::interval_mode_sends_data_on_a_schedule_even_without_changes`
//!   参照）で購読する - 値が変化したかどうかに関係なく評価ループの周期で
//!   必ず届くので、後述のレジスタ変更タイミングに依存しない安定したカウント
//!   になる。
//! - **MQTT**: `crate::mqtt` の発行モードは on_change 一択（タグ毎の
//!   interval モードは T3 で未実装 - `crate::mqtt` のモジュール doc comment
//!   参照）なので、代わりにテスト側がソーク走行中ずっとレジスタ値を
//!   単調増加させ続け（収集周期と同じ 100ms 間隔）、250ms の MQTT 評価
//!   ループが毎ティック「前回発行値と違う」を検知できるようにする。
//!
//! ## メモリ増加の検証（実装判断）
//!
//! `working_set_bytes()`（[`mem_probe`]）でこのテストプロセス自身の RSS を
//! ソーク走行中サンプリングし、開始/終了値を `println!` でログする
//! （`--nocapture`で可視）。banto-hub は Windows 専用前提（tag-server-design.md
//! §8「Windows 専用前提は tstore と同じ」）なので Win32
//! `GetProcessMemoryInfo`を直接呼ぶ薄い FFI ラッパーとし、新規 crate
//! 依存は追加していない（tokio/mio/tempfile 等が既に`windows-sys 0.61`を
//! 依存木に持っているため、`[target.'cfg(windows)'.dev-dependencies]`への
//! 追加は新しい依存ノードを増やさない - `Cargo.toml`のコメント参照）。
//! 非 Windows ビルド（`cargo check --workspace`等のクロスプラットフォーム
//! カバレッジ用）は`None`を返すフォールバックにしてある。
//!
//! ハーネス自身がメモリを溜めないこと（#343）: RSS サンプルは全件保持せず
//! 件数/最小/最大/最初/最後だけの [`RssStats`] に畳み、MQTT の受信も payload
//! を保持せず `AtomicU64` で数えるだけにしてある（以前は両方を全件 `Vec` に
//! 溜めており、72h で約 7MB/h 増えて RSS の目視判定を自分で汚していた）。
//!
//! 途中経過（#343）: `SOAK_PROGRESS_SECS`（既定 3600、0 で無効）秒ごとに
//! WS `data` 受信数・MQTT publish 数・RSS（現在/最小/最大）の累計を stdout へ
//! 出す（`--nocapture` で可視）ので、途中で落ちても情報が残る。収集行数は
//! 走行中に数えると tstore の全ファイルを読むことになり走行を乱すので、
//! 途中経過には含めず終了時にだけ出す。
//!
//! ただし**このログはあくまで診断用の観測であって、合否判定には使わない**
//! （60秒程度の走行時間ではアロケータのウォームアップ/断片化の揺らぎを
//! リーク兆候と誤検知しかねない）。「メモリ増加なし」という出荷条件の
//! 実際の判定は、72h 本番ソーク走行中にタスクマネージャ/`Get-Process`で
//! 目視確認する運用手順として docs/hub/banto-hub-operations.md に記載した -
//! このリポジトリの既存流儀（CI: タイミングの緩い自動チェック / 実機・
//! 長時間: オーナー実施の手順書）に合わせた判断。
//!
//! ## 欠測ゼロの検証
//!
//! 収集行数・WS `data`受信数・MQTT publish 受信数それぞれについて、経過
//! 時間と周期から求めた理論値に対する緩い下限だけを assert する
//! （banto-collect の`long_soak_sixty_seconds`「理論値600に対し500超えている
//! こと」と同じ考え方 - 短時間版は CI 揺らぎを見込んでさらに緩くしてある）。
//!
//! ## ヘルパーの重複について
//!
//! `tests/stream.rs`/`tests/mqtt.rs`と重なるヘルパー（`fast_options`・
//! `wait_until`・rumqttd 起動一式・`LiveSubscriber`等）はこのファイルにも
//! 複製している - 各`tests/*.rs`は独立バイナリとしてコンパイルされ、
//! private helper を共有できないため（両ファイルのモジュール doc comment に
//! 同じ注記がある）。`TempEnv`は`tests/common/mod.rs`に集約済み
//! （2026-08-08、テスト一時ディレクトリリークの根治）。

use banto_hub_core::db::Db;
use banto_hub_core::rest::user_session_lookup;
use banto_server::SessionValidation;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use banto_collect::{BackoffConfig, CollectorOptions};
use banto_hub_core::api_keys::ApiKeysService;
use banto_hub_core::audit::AuditLogService;
use banto_hub_core::broker_glue::{BrokerSimRegistry, HubSessions};
use banto_hub_core::computed::{ComputedEngine, ServerTagStore};
use banto_hub_core::controller::{CollectionController, CollectionState, RunMode};
use banto_hub_core::db::init_db;
use banto_hub_core::grpc::{GrpcServer, GrpcService};
use banto_hub_core::hub::CollectorManager;
use banto_hub_core::local_admin::LocalAdminService;
use banto_hub_core::mqtt::MqttPublisher;
use banto_hub_core::rest::api_router;
use banto_hub_core::settings::MqttSettings;
use banto_hub_core::settings::SettingsService;
use banto_hub_core::users::UsersService;
use banto_hub_core::write_audit::WriteAuditService;
use banto_hub_core::write_control::WriteControl;
use banto_hub_core::write_rate::{WriteRateLimitConfig, WriteRateLimiter};
use banto_plc::modbus::simulator::Simulator;
use banto_server::{start, AuthState, Identity, ServerConfig};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
    TagInput, TagService,
};
use banto_tstore::{SystemClock, TsReader};
use futures_util::{SinkExt, StreamExt};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::sync::{broadcast, Mutex as AsyncMutex};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type WsStream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

// ---------------------------------------------------------------------------
// メモリサンプリング（このファイルのモジュール doc comment「メモリ増加の
// 検証」参照）
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod mem_probe {
    //! `GetProcessMemoryInfo`（psapi.dll、`Cargo.toml`の
    //! `[target.'cfg(windows)'.dev-dependencies]`に追加した`windows-sys`
    //! 経由）でこのプロセス自身の working set（RSS 相当）を読む、診断専用の
    //! 薄いラッパー。呼び出し失敗時は`None`を返す（panic しない - 合否判定
    //! には使わない値であるため、失敗しても呼び出し側のソーク走行自体を
    //! 止める理由にはならない）。

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    pub fn working_set_bytes() -> Option<u64> {
        unsafe {
            let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let process: HANDLE = GetCurrentProcess();
            let ok = GetProcessMemoryInfo(process, &mut counters, counters.cb);
            if ok != 0 {
                Some(counters.WorkingSetSize as u64)
            } else {
                None
            }
        }
    }
}

#[cfg(not(windows))]
mod mem_probe {
    //! banto-hub は Windows 専用前提（tag-server-design.md §8「Windows
    //! 専用前提は tstore と同じ」）- 非 Windows は`cargo check --workspace`
    //! 等のクロスプラットフォームカバレッジのためにビルドが通ればよく、
    //! メモリサンプリング自体は常に利用不可（`None`）でよい。

    pub fn working_set_bytes() -> Option<u64> {
        None
    }
}

// ---------------------------------------------------------------------------
// テスト用足場（`tests/stream.rs`/`tests/mqtt.rs`と重複 - このファイルの
// モジュール doc comment「ヘルパーの重複について」参照）
// ---------------------------------------------------------------------------

mod common;
use common::TempEnv;

/// Temp-dir prefix passed to `TempEnv::new` (see `tests/common/mod.rs`).
const TEMP_ENV_PREFIX: &str = "banto-hub-soak-it";

/// PLC 収集の周期(ms)。WS の`interval_ms`下限クランプ（250ms、
/// `EVAL_TICK_MS`）より十分速く、かつソーク走行中のレジスタ変更ティック
/// （[`run_soak`]参照）とも一致させる。
const PERIOD_MS: i64 = 100;

/// WS `mode: "interval"`/MQTT on_change 評価ループの固定周期
/// （`crate::subscribe_core::EVAL_TICK_MS`/`crate::mqtt`の同名定数と同じ値 -
/// このテストは`banto-hub-core`のプライベート定数を見られないので値だけ
/// 複製する）。
const EVAL_TICK_MS: i64 = 250;

fn fast_options() -> CollectorOptions {
    CollectorOptions {
        backoff: BackoffConfig {
            base: Duration::from_millis(20),
            max: Duration::from_millis(100),
        },
        connect_timeout: Duration::from_millis(500),
        response_timeout: Duration::from_millis(500),
        writer_options: banto_tstore::WriterOptions {
            max_buffered_rows: 1,
            flush_interval_ms: 0,
        },
    }
}

fn conn_input(name: &str, port: u16) -> PlcConnectionInput {
    PlcConnectionInput {
        name: name.to_string(),
        protocol: "modbus-tcp".to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        unit_id: 1,
        enabled: true,
        simulation: false,

        word_order: "low_high".to_string(),
        cpu_type: None,
        database: None,
        username: None,
        secrets: Default::default(),
        settings: None,
    }
}

fn group_input(name: &str, conn_id: i64, period_ms: i64) -> CollectionGroupInput {
    CollectionGroupInput {
        name: name.to_string(),
        plc_connection_id: conn_id,
        period_ms,
        enabled: true,
        default_writable: true,
        query_sql: None,
    }
}

fn tag_input(name: &str, group_id: i64, address: &str, data_type: &str) -> TagInput {
    TagInput {
        comment: None,
        name: name.to_string(),
        collection_group_id: group_id,
        address: address.to_string(),
        data_type: data_type.to_string(),
        string_length: None,
        string_encoding: "utf8".to_string(),
        raw_lo: None,
        raw_hi: None,
        eng_lo: None,
        eng_hi: None,
        unit: None,
        decimals: 0,
        enabled: true,
        writable: false,
        write_kind: None,
        tag_kind: "plc".to_string(),
        expression: None,
        retain: false,
        expected_revision: None,
    }
}

async fn wait_until<F, Fut>(timeout: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if predicate().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `crates/banto-collect/tests/integration.rs::read_single_group_rows`と同じ
/// 手法(`stop()`/`manager.shutdown()`後(flush 済み)に tstore ファイルを直接
/// 開いて全行を読む)だが、**ファイルが複数でもよい**: tstore はローカル日付で
/// ファイルを切り替えるので、日付をまたぐ走行(72h なら 4 ファイル)でも
/// 全ファイルの先頭グループを読んで ptime 昇順に連結する(#343)。
/// 各ファイルは 1 グループだけを持つ前提(このソークの構成)。
async fn read_all_group_rows(data_dir: &Path) -> Vec<banto_tstore::Sample> {
    let files = banto_tstore::list_data_files(data_dir).expect("list files");
    assert!(!files.is_empty(), "expected at least one data file");
    let mut rows = Vec::new();
    for file in &files {
        let reader = TsReader::open(&file.path).await.expect("open reader");
        let group_key = reader.groups()[0].key.clone();
        rows.extend(
            reader
                .read_range(&group_key, 0, i64::MAX)
                .await
                .expect("read range"),
        );
    }
    rows.sort_by_key(|row| row.ptime_ms);
    rows
}

// --- in-process MQTT ブローカー(rumqttd) - `tests/mqtt.rs`から複製 ---------

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free port");
    listener.local_addr().expect("local_addr").port()
}

fn rumqttd_config(port: u16) -> rumqttd::Config {
    let router = rumqttd::RouterConfig {
        max_connections: 100,
        max_outgoing_packet_count: 200,
        max_segment_size: 1024 * 1024,
        max_segment_count: 10,
        ..Default::default()
    };
    let mut v4 = std::collections::HashMap::new();
    v4.insert(
        "1".to_string(),
        rumqttd::ServerSettings {
            name: "v4-1".to_string(),
            listen: format!("127.0.0.1:{port}")
                .parse()
                .expect("valid listen addr"),
            tls: None,
            next_connection_delay_ms: 1,
            connections: rumqttd::ConnectionSettings {
                connection_timeout_ms: 5000,
                max_payload_size: 20480,
                max_inflight_count: 100,
                auth: None,
                external_auth: None,
                dynamic_filters: true,
            },
        },
    );
    rumqttd::Config {
        id: 0,
        router,
        v4: Some(v4),
        v5: None,
        ws: None,
        cluster: None,
        console: None,
        bridge: None,
        prometheus: None,
        metrics: None,
    }
}

async fn start_test_broker() -> u16 {
    for attempt in 1..=3 {
        let port = free_port();
        let mut broker = rumqttd::Broker::new(rumqttd_config(port));
        std::thread::spawn(move || {
            let _ = broker.start();
        });

        let up = wait_until(Duration::from_secs(4), || async move {
            tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
        })
        .await;
        if up {
            return port;
        }
        eprintln!(
            "banto-hub soak test: rumqttd がポート {port} で起動確認できません(試行 {attempt}/3) - 新しいポートで再試行します"
        );
    }
    panic!("rumqttd が3回の試行後も起動しませんでした");
}

/// `tests/mqtt.rs::LiveSubscriber`と同じく、1本の接続を張りっぱなしにして
/// 「今何件届いているか」をポーリングできるようにする。ただし**ソーク版は
/// payload を保持せず件数だけを`AtomicU64`で数える**(`mqtt.rs`版は届いた
/// メッセージを全件`Vec`に溜める。短い試験なら問題ないが、72h では約 100 万件・
/// 約 7MB/h になりハーネス自身が RSS 判定を汚すため、#343)。
struct LiveSubscriber {
    received: Arc<AtomicU64>,
    _task: tokio::task::JoinHandle<()>,
}

impl LiveSubscriber {
    async fn subscribe(port: u16, client_id: &str, filter: &str) -> Self {
        let mut options = MqttOptions::new(client_id, "127.0.0.1", port);
        options.set_keep_alive(Duration::from_secs(5));
        let (client, mut eventloop) = AsyncClient::new(options, 64);
        client
            .subscribe(filter, QoS::AtLeastOnce)
            .await
            .expect("subscribe");

        let received = Arc::new(AtomicU64::new(0));
        let received_for_task = received.clone();
        let task = tokio::spawn(async move {
            loop {
                match eventloop.poll().await {
                    Ok(Event::Incoming(Packet::Publish(_))) => {
                        received_for_task.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        });
        Self {
            received,
            _task: task,
        }
    }

    fn count(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }
}

// --- hub テストアプリ(実サーバー) - `tests/stream.rs`から複製 --------------

struct TestApp {
    // `Option`, not a bare `RunningServer`: `run_soak` needs to move it out
    // (via `.take()`) to call `RunningServer::stop(self)` - TestApp
    // implementing `Drop` (below) forbids partially moving a field out of
    // it otherwise (`error[E0509]`).
    server: Option<banto_server::RunningServer>,
    token: String,
    pool: SqlitePool,
    manager: Arc<CollectorManager>,
    mqtt: Arc<MqttPublisher>,
    /// 製品と同じ入口で収集を起こす（router には渡さない）。
    controller: Arc<CollectionController>,
    env: TempEnv,
}

// See `tests/common/mod.rs`'s module doc ("Why `TestApp` also needs
// `shutdown_test_app`") for why this is required, not optional. This file
// already calls `app.manager.shutdown()` explicitly at the end of its own
// tests (see the module doc's "ヘルパーの重複について" / soak flow) - this
// `Drop` impl makes that shutdown idempotent (a second `shutdown()` call is
// a harmless no-op) and covers any path that doesn't call it explicitly.
impl Drop for TestApp {
    fn drop(&mut self) {
        common::shutdown_test_app(&self.manager, &self.pool);
    }
}

impl TestApp {
    /// 登録の後に catalog を commit して、通常運転（`Configured`）で収集を
    /// 起こす（製品の「設定を保存 → 収集開始」と同じ順）。
    /// 起動に失敗すると `start` は `Ok(Faulted)` を返すので、`Running` まで確かめる。
    async fn commit_and_start(&self) {
        self.controller
            .commit_catalog_and_apply_live()
            .await
            .expect("commit catalog after seeding");
        let status = self
            .controller
            .start(RunMode::Configured)
            .await
            .expect("収集を開始できる");
        assert_eq!(status.state, CollectionState::Running, "{status:?}");
    }

    fn ws_url(&self, path: &str) -> String {
        format!(
            "ws://127.0.0.1:{}{path}",
            self.server
                .as_ref()
                .expect("server not yet stopped")
                .local_addr()
                .port()
        )
    }
}

async fn test_app(label: &str) -> TestApp {
    let env = TempEnv::new(TEMP_ENV_PREFIX, label);
    let pool = init_db(env.registry_path()).await.expect("init_db");

    let users = UsersService::new(Db::Sqlite(pool.clone()));
    let audit = AuditLogService::new(Db::Sqlite(pool.clone()));
    users
        .create_user(
            "testadmin",
            "password123",
            "管理者",
            banto_hub_core::users::Role::Admin,
        )
        .await
        .expect("setup_first_user");

    let verify_users = users.clone();
    let verify_users_lookup = users.clone();
    let auth = AuthState::new(
        move |u: String, p: String| {
            let users = verify_users.clone();
            Box::pin(async move {
                match users.verify(&u, &p).await {
                    Ok(Some(identity)) => Some(Identity {
                        id: identity.username,
                        name: identity.display_name,
                        role: identity.role.to_string(),
                        account_id: None,
                    }),
                    _ => None,
                }
            })
        },
        SessionValidation::lookup(user_session_lookup(verify_users_lookup)),
    );
    let token = auth
        .login("testadmin", "password123")
        .await
        .expect("admin login");

    let sessions = Arc::new(HubSessions::new(
        banto_broker::BackoffConfig::default(),
        common::hub_drivers(),
    ));
    let sim_registry = Arc::new(BrokerSimRegistry::new());
    let computed = Arc::new(ComputedEngine::new(Arc::new(ServerTagStore::new())));
    let manager = Arc::new(CollectorManager::new(
        pool.clone(),
        env.data_dir(),
        Arc::new(SystemClock),
        fast_options(),
        sessions,
        sim_registry,
        computed,
    ));
    manager
        .commit_catalog(&banto_collect::RegistrySnapshot::load(&pool).await.unwrap())
        .await
        .expect("initial catalog commit");

    let api_keys = ApiKeysService::new(pool.clone());
    let (events_tx, _rx) = broadcast::channel(16);
    let write_control = Arc::new(WriteControl::new(false));
    let write_audit = WriteAuditService::new(pool.clone());
    let mqtt = Arc::new(MqttPublisher::new(manager.clone()));
    let rate_limiter = Arc::new(AsyncMutex::new(WriteRateLimiter::new(
        WriteRateLimitConfig::default(),
    )));
    let grpc_service = GrpcService::new(
        manager.clone(),
        api_keys.clone(),
        audit.clone(),
        write_audit.clone(),
        write_control.clone(),
        rate_limiter.clone(),
        events_tx.clone(),
    );
    let grpc_server = Arc::new(GrpcServer::new(grpc_service));
    let settings = SettingsService::new(Db::Sqlite(pool.clone()));
    let local_admin = LocalAdminService::load(settings, users.clone(), auth.clone())
        .await
        .expect("LocalAdminService::load");
    local_admin
        .lock_down()
        .await
        .expect("lock_down the test environment");

    let router: Router = api_router(
        users,
        audit,
        PlcConnectionService::new(pool.clone()),
        CollectionGroupService::new(pool.clone()),
        TagService::new(pool.clone()),
        api_keys,
        manager.clone(),
        auth,
        local_admin,
        events_tx,
        write_control,
        write_audit,
        // Router 側は自分の Arc クローンを持つだけで足りる - 呼び出し側
        // (`TestApp.mqtt`)は元の `mqtt` を握り続けて `apply()`/`connected()`
        // を直接叩く(REST の `PUT /api/mqtt-settings` を経由する必要はない
        // - `RunningServer` は router を消費してしまうので、そちらの経路は
        // ここでは使えない)。
        mqtt.clone(),
        grpc_server,
        rate_limiter,
        banto_hub_core::profile_paths::DEFAULT_PROFILE_ID.to_string(),
    );

    let server = start(
        ServerConfig {
            bind: "127.0.0.1".to_string(),
            port: 0,
        },
        router,
    )
    .await
    .expect("server should start");

    let controller = Arc::new(CollectionController::new(manager.clone()));
    TestApp {
        server: Some(server),
        token,
        pool,
        manager,
        mqtt,
        controller,
        env,
    }
}

// --- WS クライアントヘルパー(`tests/stream.rs`から複製、必要分のみ) -------

async fn connect_ws(
    url: &str,
    token: &str,
) -> Result<WsStream, tokio_tungstenite::tungstenite::Error> {
    let mut request = url.into_client_request().expect("valid ws url");
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {token}")
            .parse()
            .expect("valid header value"),
    );
    let (stream, _response) = connect_async(request).await?;
    Ok(stream)
}

async fn send_json(ws: &mut WsStream, value: Value) {
    ws.send(WsMessage::Text(value.to_string().into()))
        .await
        .expect("ws send should succeed");
}

async fn recv_matching(ws: &mut WsStream, predicate: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            match ws.next().await {
                Some(Ok(WsMessage::Text(text))) => {
                    let value: Value =
                        serde_json::from_str(&text).expect("server should send valid JSON");
                    if predicate(&value) {
                        return value;
                    }
                }
                Some(Ok(WsMessage::Ping(_))) | Some(Ok(WsMessage::Pong(_))) => continue,
                Some(Ok(other)) => panic!("unexpected non-text ws message: {other:?}"),
                Some(Err(err)) => panic!("ws error while waiting for a message: {err}"),
                None => panic!("connection closed while waiting for a message"),
            }
        }
    })
    .await
    .expect("timed out waiting for the expected ws message")
}

// ---------------------------------------------------------------------------
// ソーク本体
// ---------------------------------------------------------------------------

/// RSS サンプルの要約(診断用、[`mem_probe`]参照)。サンプルを全件保持せず
/// 件数/最小/最大/最初/最後だけを持つ - 72h でサンプルは約 240 万件になり、
/// 全件 `Vec` に溜めるとハーネス自身のメモリ増加が RSS 判定を汚す(#343)。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RssStats {
    count: u64,
    min: u64,
    max: u64,
    first: u64,
    last: u64,
}

impl RssStats {
    fn record(&mut self, rss: u64) {
        if self.count == 0 {
            self.min = rss;
            self.max = rss;
            self.first = rss;
        } else {
            self.min = self.min.min(rss);
            self.max = self.max.max(rss);
        }
        self.last = rss;
        self.count += 1;
    }
}

/// 途中経過の出力間隔。`SOAK_PROGRESS_SECS`(秒)で指定、既定 3600、0 で無効
/// (#343)。数値でない値は既定にフォールバックする。
fn progress_interval() -> Option<Duration> {
    let secs: u64 = std::env::var("SOAK_PROGRESS_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3600);
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// 1回のソーク走行の結果 - 収集(tstore 行数)・WS(`data`受信数)・MQTT
/// (publish 受信数)・RSS サンプルの要約(診断用、[`mem_probe`]参照)。
struct SoakReport {
    elapsed: Duration,
    collected_rows: usize,
    ws_data_messages: u64,
    mqtt_publishes: u64,
    rss_start_bytes: Option<u64>,
    rss_end_bytes: Option<u64>,
    rss: RssStats,
}

/// PLC 収集(banto-plc の Modbus TCP シミュレータ相手)+ WS 購読(`mode:
/// "interval"`) + MQTT publish(on_change)を`duration`だけ同時に維持し、
/// 3経路それぞれの受信数と RSS サンプルを集めて返す。このファイルのモジュール
/// doc comment「banto-collect との違い」参照。
async fn run_soak(label: &str, duration: Duration) -> SoakReport {
    let broker_port = start_test_broker().await;
    let mut app = test_app(label).await;
    let sim = Simulator::start().await;
    sim.set_holding_register(0, 0);

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, PERIOD_MS))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "40001", "i16"))
        .await
        .unwrap();
    app.commit_and_start().await;

    assert!(
        wait_until(Duration::from_secs(6), || async {
            app.manager
                .current_values()
                .and_then(|c| c.get("tag:1"))
                .is_some()
        })
        .await,
        "collector should observe the initial value before the soak run starts"
    );

    // MQTT を直接 apply する(REST の PUT を経由しない理由は `test_app`の
    // 対応コメント参照)。
    let mqtt_settings = MqttSettings {
        enabled: true,
        host: "127.0.0.1".to_string(),
        port: broker_port,
        client_id: format!("hub-soak-{label}"),
        username: None,
        password: None,
        prefix: "banto".to_string(),
        qos: 1,
        // EVAL_TICK_MS(250ms)より確実に短くしておき、スロットルではなく
        // 評価ループの周期そのものが発行頻度の律速になるようにする(この
        // ファイルのモジュール doc comment「MQTT」参照)。
        min_interval_ms: 100,
    };
    app.mqtt.apply(&mqtt_settings).await;
    assert!(
        wait_until(Duration::from_secs(6), || async { app.mqtt.connected() }).await,
        "mqtt publisher should connect to the in-process broker before the soak run starts"
    );

    // WS: interval モードで固定周期購読(このファイルのモジュール doc
    // comment「WebSocket」参照 - on_change ではなく interval を選ぶことで
    // レジスタ変更タイミングに依存しない安定したカウントにする)。
    let mut ws = connect_ws(&app.ws_url("/api/v1/stream"), &app.token)
        .await
        .expect("ws handshake should succeed");
    send_json(
        &mut ws,
        json!({
            "op": "subscribe",
            "id": 1,
            "tags": ["line1.fast.temp01"],
            "mode": "interval",
            "interval_ms": EVAL_TICK_MS,
        }),
    )
    .await;
    recv_matching(&mut ws, |m| m["op"] == "data" && m["id"] == 1).await; // initial snapshot

    let ws_count = Arc::new(AtomicU64::new(0));
    let ws_count_bg = ws_count.clone();
    let ws_task = tokio::spawn(async move {
        loop {
            match ws.next().await {
                Some(Ok(WsMessage::Text(text))) => {
                    if let Ok(value) = serde_json::from_str::<Value>(&text) {
                        if value["op"] == "data" && value["id"] == 1 {
                            ws_count_bg.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
                Some(Ok(WsMessage::Ping(_))) | Some(Ok(WsMessage::Pong(_))) => continue,
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return,
            }
        }
    });

    let mqtt_topic = "banto/line1/fast/temp01";
    let mqtt_sub =
        LiveSubscriber::subscribe(broker_port, &format!("sub-soak-{label}"), mqtt_topic).await;
    assert!(
        wait_until(Duration::from_secs(6), || async { mqtt_sub.count() > 0 }).await,
        "mqtt should publish the initial forced value before the timed window starts"
    );
    let mqtt_baseline = mqtt_sub.count();

    // ここから計測区間: レジスタを収集周期と同じ間隔で単調増加させ続け、
    // 収集(tstore)・WS(interval)・MQTT(on_change)の3経路すべてに継続的な
    // 値の流れを供給する。
    let rss_start = mem_probe::working_set_bytes();
    println!("soak[{label}]: start RSS = {rss_start:?} bytes");

    let started = tokio::time::Instant::now();
    let mut counter: u16 = 0;
    let mut rss = RssStats::default();
    let progress_every = progress_interval();
    let mut next_progress = progress_every.map(|every| started + every);
    while started.elapsed() < duration {
        counter = counter.wrapping_add(1);
        sim.set_holding_register(0, counter);
        tokio::time::sleep(Duration::from_millis(PERIOD_MS as u64)).await;
        if let Some(sample) = mem_probe::working_set_bytes() {
            rss.record(sample);
        }
        // 途中経過(#343): ws/mqtt/rss だけ。収集行数は数えるのに tstore の
        // 全ファイルを読む必要があり走行を乱すので終了時にだけ出す。
        if let (Some(every), Some(due)) = (progress_every, next_progress) {
            if tokio::time::Instant::now() >= due {
                println!(
                    "soak[{label}]: progress t={:?} ws_data={} mqtt_publishes={} \
                     RSS now={} min={} max={} bytes ({} samples)",
                    started.elapsed(),
                    ws_count.load(Ordering::SeqCst),
                    mqtt_sub.count().saturating_sub(mqtt_baseline),
                    rss.last,
                    rss.min,
                    rss.max,
                    rss.count
                );
                next_progress = Some(due + every);
            }
        }
    }
    // 直近の変更が3経路すべてに届き切るのを待ってから確定させる。
    tokio::time::sleep(Duration::from_millis(400)).await;
    let elapsed = started.elapsed();

    let rss_end = mem_probe::working_set_bytes();
    println!(
        "soak[{label}]: end RSS = {rss_end:?} bytes ({} samples collected, min={} max={})",
        rss.count, rss.min, rss.max
    );

    ws_task.abort();
    let ws_data_messages = ws_count.load(Ordering::SeqCst);
    let mqtt_publishes = mqtt_sub.count().saturating_sub(mqtt_baseline);

    // manager.shutdown() が Collector::stop() を呼び、tstore を flush する
    // (banto-collect の雛形と同じ「stop 後に読む」規律 - このファイルの
    // `read_all_group_rows` doc comment参照)。
    app.manager.shutdown().await;
    sim.stop();
    if let Some(server) = app.server.take() {
        server.stop().await;
    }

    let rows = read_all_group_rows(&app.env.data_dir()).await;

    SoakReport {
        elapsed,
        collected_rows: rows.len(),
        ws_data_messages,
        mqtt_publishes,
        rss_start_bytes: rss_start,
        rss_end_bytes: rss_end,
        rss,
    }
}

/// 理論値に対する緩い下限(banto-collect の雛形と同じ考え方 - CI が詰まって
/// ティックを取りこぼすことはあっても、バーストで余分に受信することはない
/// 設計なので下限だけを見る)。`fraction`が小さいほど緩い。
fn loose_lower_bound(theoretical: f64, fraction: f64) -> usize {
    (theoretical * fraction).floor().max(1.0) as usize
}

// ---------------------------------------------------------------------------
// ハーネス部品の単体テスト(#343)
// ---------------------------------------------------------------------------

/// 日付をまたいで 2 ファイルになったデータディレクトリでも、
/// `read_all_group_rows`が全行を時刻順に読む(以前は「ファイルは 1 個」の
/// assert で panic していた)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_all_group_rows_spans_files_across_a_date_boundary() {
    use banto_tstore::{GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter};

    let env = TempEnv::new(TEMP_ENV_PREFIX, "multi-file");
    let data_dir = env.data_dir();
    let config = StoreConfig {
        groups: vec![GroupConfig {
            key: "g1".to_string(),
            name: "g1".to_string(),
            period_ms: 100,
            tags: vec![TagColumn {
                key: "t1".to_string(),
                name: "t1".to_string(),
                data_type: "i16".to_string(),
                unit: None,
                decimals: 0,
            }],
        }],
    };
    // UTC オフセット 0、2026-07-12 12:00 から開始。
    let day1_ms = banto_tstore::LocalDate::new(2026, 7, 12).to_days_since_epoch() * 86_400_000
        + 12 * 3_600_000;
    let clock = Arc::new(ManualClock::new(day1_ms, 0));
    let writer = TsWriter::open(&data_dir, config, clock.clone())
        .await
        .expect("open writer");
    for i in 0..3 {
        writer
            .append("g1", day1_ms + i * 100, &[Some(i as f64)])
            .await
            .expect("append day 1");
    }
    // 翌日へ進める -> 次の append でファイルが切り替わる。
    let day2_ms = day1_ms + 86_400_000;
    clock.set_now_ms(day2_ms);
    for i in 0..4 {
        writer
            .append("g1", day2_ms + i * 100, &[Some(10.0 + i as f64)])
            .await
            .expect("append day 2");
    }
    writer.close().await.expect("close writer");

    assert_eq!(
        banto_tstore::list_data_files(&data_dir).unwrap().len(),
        2,
        "日付をまたいだので 2 ファイルになっているはず"
    );
    let rows = read_all_group_rows(&data_dir).await;
    assert_eq!(rows.len(), 7, "両日の全行が読めること");
    assert!(
        rows.windows(2).all(|w| w[0].ptime_ms <= w[1].ptime_ms),
        "ptime 昇順であること"
    );
    assert_eq!(rows[0].ptime_ms, day1_ms);
    assert_eq!(rows[6].ptime_ms, day2_ms + 300);
}

#[test]
fn rss_stats_tracks_min_max_first_last_without_keeping_samples() {
    let mut stats = RssStats::default();
    for sample in [50, 30, 90, 70] {
        stats.record(sample);
    }
    assert_eq!(
        stats,
        RssStats {
            count: 4,
            min: 30,
            max: 90,
            first: 50,
            last: 70
        }
    );
}

// ---------------------------------------------------------------------------
// 短時間版(通常 CI で毎回走る)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mini_soak_collect_ws_mqtt_stay_alive_for_several_seconds() {
    let run_secs = 5u64;
    let report = run_soak("mini", Duration::from_secs(run_secs)).await;

    let elapsed_ms = report.elapsed.as_millis() as f64;
    let theoretical_rows = elapsed_ms / PERIOD_MS as f64;
    let theoretical_eval_ticks = elapsed_ms / EVAL_TICK_MS as f64;

    println!(
        "mini-soak: {} rows in {:?} (theoretical ~{theoretical_rows:.0}), \
         {} ws data messages / {} mqtt publishes (theoretical ~{theoretical_eval_ticks:.0} each)",
        report.collected_rows, report.elapsed, report.ws_data_messages, report.mqtt_publishes
    );

    // Liveness floor, not a throughput measurement (H7 ⑤, 2026-08-08):
    // `MissedTickBehavior::Skip` (this file's module doc "タイミングの許容
    // 範囲") means a tick missed under CPU pressure is lost forever, never
    // caught up - so on a severely oversubscribed CI runner these counts can
    // crater to roughly 1/10 of the theoretical value (the same mechanism
    // behind the sibling fix to
    // `crates/banto-collect/tests/integration.rs::mini_soak_100ms_three_groups_row_counts_within_tolerance`).
    // This test's job is only to prove the 3 pipelines (collect/WS/MQTT)
    // stayed *alive* for the whole run, not to pin their exact throughput
    // (that's the #[ignore]d long soak's job - `long_soak_collect_ws_mqtt_stay_alive`
    // below keeps the tighter 60%/80% bounds since a longer run averages out
    // jitter). 1/15 is chosen to sit clearly below that worst-observed ~1/10
    // floor (a further safety margin under it) while `loose_lower_bound`'s
    // `.max(1.0)` still guarantees the assertion fails outright for a dead
    // pipeline (0 progress).
    assert!(
        report.collected_rows >= loose_lower_bound(theoretical_rows, 1.0 / 15.0),
        "expected ~{theoretical_rows:.0} collected rows in {run_secs}s @ {PERIOD_MS}ms \
         (liveness floor >=1/15 tolerated), got {}",
        report.collected_rows
    );
    assert!(
        report.ws_data_messages as usize >= loose_lower_bound(theoretical_eval_ticks, 1.0 / 15.0),
        "expected ~{theoretical_eval_ticks:.0} ws data messages (liveness floor >=1/15 tolerated), got {}",
        report.ws_data_messages
    );
    assert!(
        report.mqtt_publishes as usize >= loose_lower_bound(theoretical_eval_ticks, 1.0 / 15.0),
        "expected ~{theoretical_eval_ticks:.0} mqtt publishes (liveness floor >=1/15 tolerated), got {}",
        report.mqtt_publishes
    );
}

// ---------------------------------------------------------------------------
// 長時間版(`#[ignore]`。将来の 72h リリースゲートの種 -
// `crates/banto-collect/tests/integration.rs::long_soak_sixty_seconds`と同じ
// 運用)
// ---------------------------------------------------------------------------

/// 収集 + WS 購読 + MQTT 発行を同時に維持した長時間ソーク。既定 60 秒
/// （このセッションで実際に動作確認できる長さ）。`SOAK_DURATION_SECS`
/// 環境変数で上書き可能 - **本番の 72h 出荷判定ソーク**は
/// `SOAK_DURATION_SECS=259200 cargo test -p banto-hub-host --test soak -- \
/// --ignored --nocapture` で明示実行する(手順は
/// docs/hub/banto-hub-operations.md「72h 出荷判定ソークテスト」節、判定基準の
/// 一次ソースは docs/chronogazer/recorder-requirements.md §4・docs/hub/tag-server-design.md
/// §8)。メモリ増加の合否判定はこのテストの自動アサーションでは行わない -
/// このファイルのモジュール doc comment「メモリ増加の検証」参照。
/// `SOAK_PROGRESS_SECS`(既定 3600、0 で無効)ごとに途中経過を stdout へ出す。
#[ignore = "long-running (60s by default) soak; run explicitly with --ignored. \
            Override the duration via SOAK_DURATION_SECS (seconds) - e.g. \
            SOAK_DURATION_SECS=259200 for the real 72h release-gate run \
            (docs/hub/banto-hub-operations.md). SOAK_PROGRESS_SECS (default 3600, \
            0 = off) controls the progress lines."]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_soak_collect_ws_mqtt_stay_alive() {
    let run_secs: u64 = std::env::var("SOAK_DURATION_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let report = run_soak("long", Duration::from_secs(run_secs)).await;

    let elapsed_ms = report.elapsed.as_millis() as f64;
    let theoretical_rows = elapsed_ms / PERIOD_MS as f64;
    let theoretical_eval_ticks = elapsed_ms / EVAL_TICK_MS as f64;

    println!(
        "long-soak: {} rows in {:?} (theoretical ~{theoretical_rows:.0}), \
         {} ws data messages / {} mqtt publishes (theoretical ~{theoretical_eval_ticks:.0} each)",
        report.collected_rows, report.elapsed, report.ws_data_messages, report.mqtt_publishes
    );
    println!(
        "long-soak: RSS start={:?} bytes, end={:?} bytes, min={} max={} ({} samples) \
         (診断用ログ - 合否判定には使わない。\
         72h 本番ソークでのメモリ増加なしの判定手順は docs/hub/banto-hub-operations.md 参照)",
        report.rss_start_bytes,
        report.rss_end_bytes,
        report.rss.min,
        report.rss.max,
        report.rss.count
    );

    // 走行時間が長いほど揺らぎは平均化されるので、短時間版より厳しい下限
    // (banto-collect の long_soak_sixty_seconds が「理論値600に対し500超え」
    // = 約83%を要求するのと同じ考え方。WS/MQTT は輪をかけてネットワーク/
    // ブローカー往復が絡むぶん少し緩める)。
    assert!(
        report.collected_rows >= loose_lower_bound(theoretical_rows, 0.8),
        "expected ~{theoretical_rows:.0} collected rows in {run_secs}s @ {PERIOD_MS}ms \
         (>=80% tolerated), got {}",
        report.collected_rows
    );
    assert!(
        report.ws_data_messages as usize >= loose_lower_bound(theoretical_eval_ticks, 0.6),
        "expected ~{theoretical_eval_ticks:.0} ws data messages (>=60% tolerated), got {}",
        report.ws_data_messages
    );
    assert!(
        report.mqtt_publishes as usize >= loose_lower_bound(theoretical_eval_ticks, 0.6),
        "expected ~{theoretical_eval_ticks:.0} mqtt publishes (>=60% tolerated), got {}",
        report.mqtt_publishes
    );
}
