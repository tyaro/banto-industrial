//! OPC UA のクライアントのドライバ（`opcua`、`banto-driver-opcua`）で、ChronoGazer が
//! 記録できることを**本物の OPC UA サーバー**相手に固定する（設計
//! `docs/chronogazer/opcua-client-design.md` §6 の段 4、型は `collect_roundtrip.rs`）。
//!
//! サーバーは `banto-opcua-server` を同じプロセスに立てる（None のエンドポイントのみ、
//! `crates/banto-driver-opcua/tests/common/mod.rs` の立て方）。ChronoGazer には
//! **普通の `opcua` 接続**（`endpointUrl` = 試験サーバー・`simulation = false`）と
//! 収集グループ（100ms）・記録項目（`nsu=<名前空間 URI>;s=...` のアドレス、型は f64・
//! bit・i16）を `banto_tags` の公開サービス（REST / Tauri と同じ入口、SQL は書かない）
//! で登録し、`CollectorService::new` と同じ生成で収集する。
//!
//! 確かめること:
//!
//! * (a) 登録 → 開始で `Running`、
//! * (b) 現在値が good で、サーバー側で値を変えると現在値と履歴（`history`）に届く、
//! * (c) i16 の記録項目にサーバーが小数（1.5）を返すと、**そのタグだけ** bad で、
//!   **保存行（集約前）の値は null**、ほかのタグは good のまま記録が続く、
//! * (d) サーバーが Uncertain（値つき）を返すと、そのタグは stale。設計 §3.6 のとおり
//!   契約は 2 つに分かれる: 収集内部の現在値は値を保持する（現在値 API は stale でも
//!   `Some(7.5)` を返す。表示側が `QualityView::Stale` で値を出さない）。一方 **履歴の
//!   保存行（集約前）は値なし（null）**、
//! * (e) サーバーを止めると bad、**同じポートで立て直す**と自動で good に戻る
//!   （broker の再接続）、
//! * (a)〜(e) は周期 Read（既定）と購読（`readMode = subscribe`、発行 100ms・
//!   サンプリング 50ms）の両方で同じ確認をする。購読では再接続でセッションが作り直され、
//!   購読が張り直される、
//! * (g) 購読で、同じ接続の収集グループ 2 つ（2 つ目は 1 つ目と同じノードと別のノード）が
//!   和集合の購読から値を受ける、
//! * サーバー側で MonitoredItem の登録を数え（banto-opcua v0.3.6 の
//!   `RunningServer::monitored_items`）、購読の試験が周期 Read に戻っても通ってしまうのを
//!   防ぐ: 周期 Read は 4 タグとも `created == 0`、購読は 1。値の変化の後も増えず、
//!   再接続（新しいサーバーは 0 から数える）の後は購読で再登録されて 1。2 グループで
//!   共有するノードも `created == 1`・`live == 1`（二重登録なし）。再接続の確認に `live` は
//!   使わない（突然の切断ではセッションの期限切れまで減らない）、
//! * (f) 同じ構成で `simulation = true` の `opcua` 接続にすると、SimDevice の値で現在値が
//!   good になる（記録されない規則は `simulation_not_recorded.rs`）。
//!
//! **待ちはすべて「条件をポーリング + 上限時間」**（[`wait_until`]）。固定 sleep で
//! 緑にしない。

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use banto_opcua_server::model::{DataType, MappedValue, Quality, SampleTimestamps};
use banto_opcua_server::{OpcUaServer, RunningServer, ServerConfig, TagReading};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, ConnectionSettingsInput, PlcConnectionService,
    TagInput, TagService,
};
use banto_tstore::{list_data_files, TsReader};
use chronogazer_core::collect::{
    resolve_data_dir, validate_history_request, CollectorService, CollectorState, QualityView,
    Readout,
};
use chronogazer_core::db::init_db;
use chronogazer_core::engine::EngineConfig;
use serde_json::json;
use sqlx::SqlitePool;

/// 条件待ちの上限。再接続は broker の間隔（1〜30 秒）を含むので、余裕を取る。
/// **普段はここまで待たない** - 条件が成り立った時点で抜ける。
const WAIT_LIMIT: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// 試験サーバーの名前空間 URI（`banto-opcua-server` の既定）と、接続・グループの名前。
const TAGS_URI: &str = "urn:banto:opcua:tags";
const CONNECTION: &str = "PLC2";
const GROUP: &str = "Cell1";

/// `cond` が `Ok` を返すまでポーリングする。上限を超えたら、`what` と最後の観測を
/// 添えて落とす。
async fn wait_until<T, F, Fut>(what: &str, mut cond: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let deadline = Instant::now() + WAIT_LIMIT;
    loop {
        let last = match cond().await {
            Ok(value) => return value,
            Err(last) => last,
        };
        if Instant::now() >= deadline {
            panic!(
                "{what} が {} 秒以内に成り立たなかった（最後の観測: {last}）",
                WAIT_LIMIT.as_secs()
            );
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// 後始末を再試行する一時ディレクトリ（`collect_roundtrip.rs` と同じ理由）。
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        Self(tempfile::tempdir().expect("tempdir").keep())
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        for attempt in 1..=40 {
            match std::fs::remove_dir_all(&self.0) {
                Ok(()) => return,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) if attempt < 40 => std::thread::sleep(Duration::from_millis(50)),
                Err(err) => eprintln!("TempDir: {:?} を削除できませんでした: {err}", self.0),
            }
        }
    }
}

/// `nsu=` 形の NodeId（`PLC2.Cell1.<tag>`）。
fn node(name: &str) -> String {
    format!("nsu={TAGS_URI};s={CONNECTION}.{GROUP}.{name}")
}

fn timestamps() -> SampleTimestamps {
    let now = SystemTime::now();
    SampleTimestamps::new(Some(now), now)
}

/// 試験サーバー（None のエンドポイントのみ）を `port`（0 = 任意）で立て、試験の
/// タグを足す。`Temp`（f64）・`Flag`（bit）・`Frac`（Double、i16 の記録項目が読む）・
/// `Aging`（Double、Uncertain にする）。
async fn start_server(port: u16) -> RunningServer {
    let config = ServerConfig::default()
        .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
        .with_port(port)
        .with_none_endpoint(true)
        .with_security_policies(Vec::new());
    let server = OpcUaServer::start(config).await.expect("server starts");
    for (name, data_type, value) in [
        ("Temp", DataType::Double, MappedValue::Double(20.0)),
        ("Flag", DataType::Boolean, MappedValue::Boolean(true)),
        ("Frac", DataType::Double, MappedValue::Double(3.0)),
        ("Aging", DataType::Double, MappedValue::Double(5.0)),
    ] {
        server
            .add_tag_reading(
                CONNECTION,
                GROUP,
                name,
                TagReading::typed(data_type, Some(value), Quality::Good, timestamps()),
            )
            .expect("add tag");
    }
    server
}

fn set_double(server: &RunningServer, name: &str, value: f64, quality: Quality) {
    server
        .update_tag_reading(
            CONNECTION,
            GROUP,
            name,
            TagReading::new(DataType::Double, Some(value), quality, timestamps()),
        )
        .expect("update");
}

fn set_flag(server: &RunningServer, value: bool) {
    server
        .update_tag_reading(
            CONNECTION,
            GROUP,
            "Flag",
            TagReading::typed(
                DataType::Boolean,
                Some(MappedValue::Boolean(value)),
                Quality::Good,
                timestamps(),
            ),
        )
        .expect("update");
}

/// 登録したタグの id。
struct Ids {
    conn: i64,
    group: i64,
    temp: i64,
    flag: i64,
    frac: i64,
    aging: i64,
}

/// レジストリ（本番と同じ、ドライバの登録簿つき）に「`opcua` 接続 1 / 収集グループ 1
/// （100ms）/ 記録項目 4」を入れる（周期 Read）。
async fn register(pool: &SqlitePool, endpoint: &str, simulation: bool) -> Ids {
    register_with(pool, endpoint, simulation, json!({})).await
}

/// [`register`] に、接続の `settings` へ足す欄（`readMode` など）を渡せる版。
async fn register_with(
    pool: &SqlitePool,
    endpoint: &str,
    simulation: bool,
    extra_settings: serde_json::Value,
) -> Ids {
    let mut settings = json!({ "endpointUrl": endpoint })
        .as_object()
        .cloned()
        .expect("object");
    if let Some(extra) = extra_settings.as_object() {
        settings.extend(extra.clone());
    }
    let drivers = EngineConfig::builtin_drivers();
    // 本番（REST・Tauri）と同じ入口: ドライバの `settings` で作る（平らな欄の
    // `create` は `opcua` を知らない旧い入力の規則）。
    let conn = PlcConnectionService::with_registry(pool.clone(), drivers.clone())
        .create_settings(ConnectionSettingsInput {
            name: "opcua-server".to_string(),
            protocol: "opcua".to_string(),
            enabled: true,
            simulation,
            settings,
            secrets: Default::default(),
        })
        .await
        .expect("opcua の接続を登録できる");
    let group = CollectionGroupService::with_registry(pool.clone(), drivers.clone())
        .create(CollectionGroupInput {
            name: "一巡".to_string(),
            plc_connection_id: conn.id,
            period_ms: 100,
            enabled: true,
            default_writable: false,
            query_sql: None,
        })
        .await
        .expect("収集グループを登録できる");
    let tags = TagService::with_registry(pool.clone(), drivers);
    let add = |name: &str, node_name: &str, data_type: &str| {
        let tags = tags.clone();
        let input = TagInput {
            comment: None,
            name: name.to_string(),
            collection_group_id: group.id,
            address: node(node_name),
            data_type: data_type.to_string(),
            string_length: None,
            string_encoding: "utf8".to_string(),
            raw_lo: None,
            raw_hi: None,
            eng_lo: None,
            eng_hi: None,
            unit: None,
            decimals: 1,
            enabled: true,
            writable: false,
            write_kind: None,
            tag_kind: "plc".to_string(),
            expression: None,
            retain: false,
            expected_revision: None,
        };
        async move { tags.create(input).await.expect("記録項目を登録できる").id }
    };
    Ids {
        conn: conn.id,
        group: group.id,
        temp: add("温度", "Temp", "f64").await,
        flag: add("運転", "Flag", "bit").await,
        frac: add("小数", "Frac", "i16").await,
        aging: add("古い", "Aging", "f64").await,
    }
}

/// 現在値を 1 つ読む（`(value, quality)`）。
fn current(svc: &CollectorService, tag_id: i64) -> Result<(Option<f64>, QualityView), String> {
    let Readout::Ready { data } = svc.values() else {
        return Err(svc.values().as_str().to_string());
    };
    data.get(&format!("tag:{tag_id}"))
        .map(|sample| (sample.value, sample.quality))
        .ok_or_else(|| format!("tag:{tag_id} がまだ無い"))
}

/// 現在値が `quality` で、`value_ok(value)` を満たすまで待つ。
async fn wait_current(
    svc: &CollectorService,
    what: &str,
    tag_id: i64,
    quality: QualityView,
    value_ok: impl Fn(Option<f64>) -> bool,
) {
    wait_until(what, || async {
        let (value, q) = current(svc, tag_id)?;
        if q == quality && value_ok(value) {
            Ok(())
        } else {
            Err(format!("value={value:?} quality={q:?}"))
        }
    })
    .await;
}

/// 直近 10 分の履歴で、`tag_id` の系列の点を返す（`(min, max)` の列）。
async fn history_points(
    svc: &CollectorService,
    tag_id: i64,
) -> Result<Vec<(Option<f64>, Option<f64>)>, String> {
    let now_ms = i64::try_from(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_millis(),
    )
    .expect("fits i64");
    let request = validate_history_request(&[tag_id], now_ms - 600_000, now_ms + 60_000, 600)
        .map_err(|err| format!("履歴の要求が通らない: {err:?}"))?;
    let Readout::Ready { data } = svc.history(&request).await else {
        return Err("履歴が ready でない".to_string());
    };
    data.series
        .iter()
        .find(|s| s.tag_id == tag_id)
        .map(|s| s.points.iter().map(|p| (p.min, p.max)).collect())
        .ok_or_else(|| "系列が無い".to_string())
}

/// 保存行（集約前）の 1 行。`ptime_ms` と、温度・対象タグの値。
struct StoredRow {
    ptime_ms: i64,
    temp: Option<f64>,
    target: Option<f64>,
}

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_millis(),
    )
    .expect("fits i64")
}

/// `data.dir` の全ファイルから、収集グループの**保存行（集約前）**を `ptime` 昇順で読む
/// （型は `collect_roundtrip.rs` の `count_samples_with_value`、`TsReader` で読み戻す）。
/// 各行に温度と `target` のタグの値を添える。
async fn stored_rows(
    data_dir: &Path,
    group: i64,
    temp: i64,
    target: i64,
) -> Result<Vec<StoredRow>, String> {
    let group_key = format!("grp:{group}");
    let files = list_data_files(data_dir).map_err(|err| format!("列挙に失敗: {err}"))?;
    if files.is_empty() {
        return Err("データファイルがまだ無い".to_string());
    }
    let mut rows = Vec::new();
    for file in &files {
        // 作った直後でスキーマがまだ無いことがある - それも「まだ」として待つ。
        let reader = TsReader::open(&file.path)
            .await
            .map_err(|err| format!("{} を開けない: {err}", file.path.display()))?;
        let Some(meta) = reader.group(&group_key) else {
            continue;
        };
        let column = |id: i64| {
            let key = format!("tag:{id}");
            meta.columns
                .iter()
                .position(|c| c.tag_key == key)
                .ok_or_else(|| format!("{key} の列が無い"))
        };
        let (temp_col, target_col) = (column(temp)?, column(target)?);
        let samples = reader
            .read_range(&group_key, i64::MIN, i64::MAX)
            .await
            .map_err(|err| format!("{} を読めない: {err}", file.path.display()))?;
        rows.extend(samples.iter().map(|s| StoredRow {
            ptime_ms: s.ptime_ms,
            temp: s.values.get(temp_col).copied().flatten(),
            target: s.values.get(target_col).copied().flatten(),
        }));
    }
    rows.sort_by_key(|r| r.ptime_ms);
    Ok(rows)
}

/// 区間の保存行を確かめる。`since_ms`（対象が bad / stale になったのを現在値で観測した
/// 時刻）より後から、`marker`（区間の中で変えた温度の値）が保存された行まで。
/// 良好な区間は混ざらない（`marker` の行の時点で対象はまだ戻していない）。
/// 区間に行が在り、対象の値がすべて null であることを見る。
async fn assert_interval_rows_are_null(
    data_dir: &Path,
    ids: &Ids,
    target: i64,
    since_ms: i64,
    marker: f64,
    what: &str,
) {
    let rows = wait_until(
        &format!("{what}: 温度の合図 {marker} が保存される"),
        || async {
            let rows = stored_rows(data_dir, ids.group, ids.temp, target).await?;
            if rows.iter().any(|r| r.temp == Some(marker)) {
                Ok(rows)
            } else {
                Err(format!("{} 行、合図はまだ無い", rows.len()))
            }
        },
    )
    .await;
    let end_ms = rows
        .iter()
        .find(|r| r.temp == Some(marker))
        .expect("合図の行")
        .ptime_ms;
    // 周期の `ptime_ms` は通信の前に決まるので、合図の行の時刻は `since_ms` と同じ
    // ミリ秒か、それより前にもなりうる。品質の変化を観測した後に読まれた行はどれも
    // 対象の区間なので、合図の行はいつも含め、境目は `>=` にする（#1403 のレビュー P3）。
    let interval: Vec<&StoredRow> = rows
        .iter()
        .filter(|r| r.ptime_ms == end_ms || (r.ptime_ms >= since_ms && r.ptime_ms <= end_ms))
        .collect();
    assert!(
        !interval.is_empty(),
        "{what}: 区間（{since_ms}..={end_ms}）の保存行が無い"
    );
    let values: Vec<Option<f64>> = interval.iter().map(|r| r.target).collect();
    assert!(
        values.iter().all(Option::is_none),
        "{what}: 区間の保存行に値が入っている: {values:?}"
    );
}

/// 履歴に「`pred` を満たす値の入った点」が現れるまで待つ。
async fn wait_history(
    svc: &CollectorService,
    what: &str,
    tag_id: i64,
    pred: impl Fn(f64, f64) -> bool,
) {
    wait_until(what, || async {
        let points = history_points(svc, tag_id).await?;
        if points
            .iter()
            .any(|(min, max)| matches!((min, max), (Some(lo), Some(hi)) if pred(*lo, *hi)))
        {
            Ok(())
        } else {
            Err(format!("{points:?}"))
        }
    })
    .await;
}

/// 購読の速い値（確認の待ちを短くする）。
fn subscribe_settings() -> serde_json::Value {
    json!({
        "readMode": "subscribe",
        "publishingIntervalMs": 100,
        "samplingIntervalMs": 50
    })
}

/// 値の読み方。サーバー側の MonitoredItem の登録数（`created`）で、ドライバが
/// どちらの経路を通ったかを区別する。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadPath {
    /// 周期 Read（既定）。MonitoredItem は作られない（`created == 0`）。
    Read,
    /// 購読。タグごとに 1 つ作られる（`created == 1`）。
    Subscribe,
}

impl ReadPath {
    fn settings(self) -> serde_json::Value {
        match self {
            Self::Read => json!({}),
            Self::Subscribe => subscribe_settings(),
        }
    }
    /// 1 つのサーバー（立てて 0 から数える）で、1 つのタグが持つはずの `created`。
    fn expected_created(self) -> u64 {
        match self {
            Self::Read => 0,
            Self::Subscribe => 1,
        }
    }
}

/// サーバー側が数えた、タグの Value の MonitoredItem の作成の累計（banto-opcua v0.3.6）。
fn created_of(server: &RunningServer, name: &str) -> u64 {
    server
        .monitored_items(CONNECTION, GROUP, name)
        .expect("monitored_items")
        .created
}

/// 4 タグ（Temp・Flag・Frac・Aging）の `created` が `expect` になるまで待つ。
async fn wait_created(server: &RunningServer, what: &str, expect: u64) {
    wait_until(what, || async {
        let all = ["Temp", "Flag", "Frac", "Aging"]
            .iter()
            .all(|n| created_of(server, n) == expect);
        if all {
            Ok(())
        } else {
            Err("まだ".to_string())
        }
    })
    .await;
}

/// 4 タグの `created` が `expect` のまま（増減していない）。
fn assert_created(server: &RunningServer, what: &str, expect: u64) {
    for n in ["Temp", "Flag", "Frac", "Aging"] {
        assert_eq!(created_of(server, n), expect, "{what}: {n} の created");
    }
}

/// 周期 Read（既定）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opcua_roundtrip_records_values_isolates_bad_and_stale_and_reconnects() {
    roundtrip_body(ReadPath::Read).await;
}

/// 同じ (a)〜(e) を購読（`readMode = subscribe`）でも固定する。再接続後はセッションが
/// 作り直され、購読が張り直されて値が届くこと。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opcua_subscribe_roundtrip_records_values_isolates_bad_and_stale_and_reconnects() {
    roundtrip_body(ReadPath::Subscribe).await;
}

async fn roundtrip_body(path: ReadPath) {
    let dir = TempDir::new();
    let pool = init_db(&dir.path().join("chronogazer.sqlite3"))
        .await
        .expect("設定 DB を初期化できる");
    let data_dir = resolve_data_dir(dir.path(), "./data");

    let server = start_server(0).await;
    let port = server.local_addr().port();
    let endpoint = server.endpoint().to_owned();
    let ids = register_with(&pool, &endpoint, false, path.settings()).await;
    let svc = CollectorService::new(
        pool.clone(),
        data_dir.clone(),
        EngineConfig::builtin_drivers(),
    );

    // (a) 開始して Running。
    let outcome = svc.start().await.expect("収集を開始できる");
    assert!(
        !outcome.pending,
        "開始が打ち切られた（{:?}）",
        outcome.status
    );
    assert!(
        matches!(svc.state(), CollectorState::Running { tags: 4, .. }),
        "開始後の状態: {:?}",
        svc.state()
    );

    // (b) 現在値が good で、サーバー側の値の変更が現在値・履歴に届く。
    wait_current(
        &svc,
        "温度が good で 20.0",
        ids.temp,
        QualityView::Good,
        |v| v == Some(20.0),
    )
    .await;
    wait_current(
        &svc,
        "運転（bit）が good で 1",
        ids.flag,
        QualityView::Good,
        |v| v == Some(1.0),
    )
    .await;
    wait_current(
        &svc,
        "小数（i16）が good で 3",
        ids.frac,
        QualityView::Good,
        |v| v == Some(3.0),
    )
    .await;
    set_double(&server, "Temp", 25.5, Quality::Good);
    wait_current(
        &svc,
        "温度が 25.5 に変わる",
        ids.temp,
        QualityView::Good,
        |v| v == Some(25.5),
    )
    .await;
    set_flag(&server, false);
    wait_current(
        &svc,
        "運転が 0 に変わる",
        ids.flag,
        QualityView::Good,
        |v| v == Some(0.0),
    )
    .await;
    wait_history(&svc, "履歴に 25.5 が入る", ids.temp, |_, hi| {
        hi == 25.5
    })
    .await;
    // 経路の区別: 購読ならサーバーで 4 タグとも登録が 1 つ、周期 Read なら 0。
    wait_created(&server, "経路ごとの登録数になる", path.expected_created()).await;

    // (c) i16 に小数（1.5）: そのタグだけ bad、保存行は null、ほかは good のまま。
    set_double(&server, "Frac", 1.5, Quality::Good);
    wait_current(
        &svc,
        "小数（i16）が bad になる",
        ids.frac,
        QualityView::Bad,
        |v| v.is_none(),
    )
    .await;
    assert_eq!(
        current(&svc, ids.temp).map(|(_, q)| q),
        Ok(QualityView::Good),
        "ほかのタグは good のまま"
    );
    // 画面側（現在値の品質）は上で見た。履歴は別の契約: bad の区間の保存行（集約前）は
    // 値なし。bad を観測した後から、区間の中で変えた温度（26.5）の保存行までを見る
    // （集約した `max` では、同じバケットの 3 に 1.5 が隠れる回帰を見逃す）。
    let bad_since = now_ms();
    set_double(&server, "Temp", 26.5, Quality::Good);
    wait_current(
        &svc,
        "bad の間も温度の記録が続く",
        ids.temp,
        QualityView::Good,
        |v| v == Some(26.5),
    )
    .await;
    assert_interval_rows_are_null(&data_dir, &ids, ids.frac, bad_since, 26.5, "bad（小数）").await;
    // 戻すと good に戻る。
    set_double(&server, "Frac", 2.0, Quality::Good);
    wait_current(
        &svc,
        "小数（i16）が good に戻る",
        ids.frac,
        QualityView::Good,
        |v| v == Some(2.0),
    )
    .await;

    // (d) Uncertain（値つき）: 現在値は stale（値は保持）、履歴の保存行は値なし。
    wait_current(
        &svc,
        "古いが good で 5",
        ids.aging,
        QualityView::Good,
        |v| v == Some(5.0),
    )
    .await;
    set_double(&server, "Aging", 7.5, Quality::Stale);
    wait_current(
        &svc,
        "古いが stale になる",
        ids.aging,
        QualityView::Stale,
        |v| v == Some(7.5),
    )
    .await;
    // 履歴は別の契約: stale の区間の保存行（集約前）は値なし。stale を観測した後から、
    // 区間の中で変えた温度（27.0）の保存行までを見る。
    let stale_since = now_ms();
    set_double(&server, "Temp", 27.0, Quality::Good);
    assert_interval_rows_are_null(
        &data_dir,
        &ids,
        ids.aging,
        stale_since,
        27.0,
        "stale（古い）",
    )
    .await;

    // 値の変化を確かめた後も登録は増えない（毎周期の読みで作り直さない）。
    assert_created(&server, "値の変化の後", path.expected_created());

    // (e) サーバーを止める → bad。同じポートで立て直す → 自動で good。
    server.shutdown().await.expect("server stops");
    wait_current(
        &svc,
        "止めたら温度が bad",
        ids.temp,
        QualityView::Bad,
        |v| v.is_none(),
    )
    .await;
    wait_current(
        &svc,
        "止めたら運転も bad",
        ids.flag,
        QualityView::Bad,
        |v| v.is_none(),
    )
    .await;
    let server = start_server(port).await;
    assert_eq!(server.local_addr().port(), port, "同じポートで立ち直った");
    set_double(&server, "Temp", 30.0, Quality::Good);
    wait_current(
        &svc,
        "立て直したら温度が good に戻る",
        ids.temp,
        QualityView::Good,
        |v| v == Some(30.0),
    )
    .await;
    // 新しいサーバーは 0 から数える。購読は再接続で張り直されて 1、周期 Read は 0 のまま。
    wait_until("再接続後の温度の登録数", || async {
        let n = created_of(&server, "Temp");
        if n == path.expected_created() {
            Ok(())
        } else {
            Err(format!("Temp の created = {n}"))
        }
    })
    .await;
    wait_history(
        &svc,
        "再接続後の値が履歴に入る",
        ids.temp,
        |_, hi| hi == 30.0,
    )
    .await;

    svc.stop().await.expect("収集を停止できる");
    assert_eq!(svc.state(), CollectorState::Stopped);
    server.shutdown().await.expect("server stops");
    pool.close().await;
}

/// 購読ならではの確認: **同じ接続に収集グループが 2 つ**あり、2 つ目のグループが
/// 1 つ目と同じノード（Temp）と別のノード（Extra）を読む。セッションは登録ノードの
/// 和集合を購読し、`latest` を各グループの read の並びへ写すので、両方のグループの
/// タグが good で、値の変化が両方に届く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opcua_subscribe_serves_two_groups_on_one_connection() {
    let dir = TempDir::new();
    let pool = init_db(&dir.path().join("chronogazer.sqlite3"))
        .await
        .expect("設定 DB を初期化できる");
    let data_dir = resolve_data_dir(dir.path(), "./data");
    let server = start_server(0).await;
    server
        .add_tag_reading(
            CONNECTION,
            GROUP,
            "Extra",
            TagReading::typed(
                DataType::Double,
                Some(MappedValue::Double(40.0)),
                Quality::Good,
                timestamps(),
            ),
        )
        .expect("add tag");
    let endpoint = server.endpoint().to_owned();
    let ids = register_with(&pool, &endpoint, false, subscribe_settings()).await;
    let drivers = EngineConfig::builtin_drivers();
    let group2 = CollectionGroupService::with_registry(pool.clone(), drivers.clone())
        .create(CollectionGroupInput {
            name: "二つ目".to_string(),
            plc_connection_id: ids.conn,
            period_ms: 100,
            enabled: true,
            default_writable: false,
            query_sql: None,
        })
        .await
        .expect("2 つ目の収集グループを登録できる");
    let tags = TagService::with_registry(pool.clone(), drivers);
    let add2 = |name: &str, node_name: &str| {
        let tags = tags.clone();
        let input = TagInput {
            comment: None,
            name: name.to_string(),
            collection_group_id: group2.id,
            address: node(node_name),
            data_type: "f64".to_string(),
            string_length: None,
            string_encoding: "utf8".to_string(),
            raw_lo: None,
            raw_hi: None,
            eng_lo: None,
            eng_hi: None,
            unit: None,
            decimals: 1,
            enabled: true,
            writable: false,
            write_kind: None,
            tag_kind: "plc".to_string(),
            expression: None,
            retain: false,
            expected_revision: None,
        };
        async move { tags.create(input).await.expect("記録項目を登録できる").id }
    };
    let temp2 = add2("温度（二つ目）", "Temp").await;
    let extra2 = add2("追加", "Extra").await;
    let svc = CollectorService::new(pool.clone(), data_dir, EngineConfig::builtin_drivers());
    let outcome = svc.start().await.expect("収集を開始できる");
    assert!(
        !outcome.pending,
        "開始が打ち切られた（{:?}）",
        outcome.status
    );
    assert!(
        matches!(svc.state(), CollectorState::Running { tags: 6, .. }),
        "開始後の状態: {:?}",
        svc.state()
    );
    for (what, id, expect) in [
        ("1 つ目の温度", ids.temp, 20.0),
        ("2 つ目の温度", temp2, 20.0),
        ("2 つ目の追加", extra2, 40.0),
    ] {
        wait_current(
            &svc,
            &format!("{what}が good で {expect}"),
            id,
            QualityView::Good,
            |v| v == Some(expect),
        )
        .await;
    }
    set_double(&server, "Temp", 33.5, Quality::Good);
    set_double(&server, "Extra", 44.5, Quality::Good);
    wait_current(
        &svc,
        "1 つ目の温度が 33.5 に変わる",
        ids.temp,
        QualityView::Good,
        |v| v == Some(33.5),
    )
    .await;
    wait_current(
        &svc,
        "2 つ目の温度（同じノード）も 33.5 に変わる",
        temp2,
        QualityView::Good,
        |v| v == Some(33.5),
    )
    .await;
    wait_current(
        &svc,
        "2 つ目の追加が 44.5 に変わる",
        extra2,
        QualityView::Good,
        |v| v == Some(44.5),
    )
    .await;
    wait_history(
        &svc,
        "履歴（2 つ目の追加）に 44.5 が入る",
        extra2,
        |_, hi| hi == 44.5,
    )
    .await;
    // 共有ノード（Temp）も別ノード（Extra）も登録は 1 つだけ（二重登録なし）。
    for n in ["Temp", "Extra"] {
        let c = server
            .monitored_items(CONNECTION, GROUP, n)
            .expect("monitored_items");
        assert_eq!((c.created, c.live), (1, 1), "{n} の登録（二重登録なし）");
    }
    svc.stop().await.expect("収集を停止できる");
    server.shutdown().await.expect("server stops");
    pool.close().await;
}

/// (f) `simulation = true` の `opcua` 接続: サーバーを立てなくても、SimDevice の値で
/// 現在値が good になる（NodeId 形のアドレスでも SimDevice が動く）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opcua_simulation_connection_serves_sim_values() {
    let dir = TempDir::new();
    let pool = init_db(&dir.path().join("chronogazer.sqlite3"))
        .await
        .expect("設定 DB を初期化できる");
    let data_dir = resolve_data_dir(dir.path(), "./data");
    // 向き先の無い endpointUrl（シミュレーションは接続しない）。
    let ids = register(&pool, "opc.tcp://127.0.0.1:1", true).await;
    let svc = CollectorService::new(pool.clone(), data_dir, EngineConfig::builtin_drivers());
    svc.start().await.expect("収集を開始できる");
    for (what, id) in [("温度", ids.temp), ("運転", ids.flag), ("小数", ids.frac)] {
        wait_until(&format!("{what} が SimDevice の値で good"), || async {
            let (value, quality) = current(&svc, id)?;
            if quality == QualityView::Good && value.is_some() {
                Ok(())
            } else {
                Err(format!("value={value:?} quality={quality:?}"))
            }
        })
        .await;
    }
    svc.stop().await.expect("収集を停止できる");
    pool.close().await;
}
