//! #1502 段 1b(docs/hub/hub-heartbeat-write-design.md §7 の core の試験): 生存信号のタグへの
//! 書込みの監査・状態・専用の上限。実機ではなく、届いた値を記録し、決まった生の値で失敗・
//! 不確かを返す偽の Modbus のセッションで確かめる。上限の窓は `ManualClock` で進める
//! (実時間を待たない)。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use banto_driver_api::{
    BoxFuture, ConnectContext, DeviceError, DriverBase, DriverEntry, DriverRegistry, FatalError,
    ItemError, KindName, Session, SessionDriver, Settings, TagSpec, Value, WriteItem,
};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, TagInput, TagService,
};

use super::{
    admin_write_target, execute_write, execute_write_batch, ExternalChannel, RequestedValue,
    WriteDeps, WriteMeta, WritePrincipal, WriteRejection,
};
use crate::api_keys::{ApiKeyContext, ApiKeysService};
use crate::audit::AuditActor;
use crate::broker_glue::{BrokerSimRegistry, HubDrivers, HubSessions};
use crate::heartbeat::{HeartbeatRegistry, HeartbeatSnapshot, ManualClock};
use crate::hub::CollectorManager;
use crate::test_support::FakePlcDriver;
use crate::write_audit::WriteAuditService;
use crate::write_control::WriteControl;

/// この値を書くと、確かな失敗(機器の拒否)になる。
const FAIL_RAW: f64 = 990.0;
/// この値を書くと、結果の分からない書込みになる。
const UNCERTAIN_RAW: f64 = 770.0;
/// この値を書くと、300 ms 待ってから成功する(書込みの途中で切り替える試験)。
const SLOW_OK_RAW: f64 = 550.0;
/// この値を書くと、300 ms 待ってから確かな失敗になる。
const SLOW_FAIL_RAW: f64 = 560.0;

struct RecordingDriver {
    inner: FakePlcDriver,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl DriverBase for RecordingDriver {
    fn descriptor(&self) -> &banto_driver_api::DriverDescriptor {
        self.inner.descriptor()
    }
    fn validate_config(&self, settings: &Settings) -> Vec<banto_driver_api::FieldError> {
        self.inner.validate_config(settings)
    }
    fn parse_address(
        &self,
        text: &str,
        kind: &banto_driver_api::TagKind,
    ) -> Result<banto_driver_api::DriverAddress, banto_driver_api::AddressError> {
        self.inner.parse_address(text, kind)
    }
    fn offset_address(
        &self,
        canonical: &str,
        kind: &banto_driver_api::TagKind,
        n: i64,
    ) -> Result<String, banto_driver_api::AddressError> {
        self.inner.offset_address(canonical, kind, n)
    }
    fn address_help(&self) -> String {
        self.inner.address_help()
    }
    fn settings_schema(&self) -> banto_driver_api::SettingsSchema {
        self.inner.settings_schema()
    }
    fn supported_kinds(&self) -> Vec<KindName> {
        self.inner.supported_kinds()
    }
}

impl SessionDriver for RecordingDriver {
    fn connect(
        &self,
        _settings: &Settings,
        _cx: ConnectContext,
    ) -> BoxFuture<'static, Result<Box<dyn Session>, FatalError>> {
        let seen = Arc::clone(&self.seen);
        Box::pin(async move { Ok(Box::new(RecordingSession { seen }) as Box<dyn Session>) })
    }
}

struct RecordingSession {
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Session for RecordingSession {
    fn read_batch<'a>(
        &'a mut self,
        specs: &'a [TagSpec],
    ) -> BoxFuture<'a, Result<Vec<Result<Value, ItemError>>, FatalError>> {
        Box::pin(async move { Ok(specs.iter().map(|_| Ok(Value::F64(0.0))).collect()) })
    }

    fn write_batch<'a>(
        &'a mut self,
        items: &'a [WriteItem],
    ) -> BoxFuture<'a, Result<Vec<Result<(), ItemError>>, FatalError>> {
        Box::pin(async move {
            // 同時に来た要求が重なるように、少し待ってから答える。
            tokio::time::sleep(Duration::from_millis(5)).await;
            if items.iter().any(|item| {
                item.value == Value::F64(SLOW_OK_RAW) || item.value == Value::F64(SLOW_FAIL_RAW)
            }) {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            Ok(items
                .iter()
                .map(|item| {
                    self.seen.lock().unwrap().push(item.value.clone());
                    if item.value == Value::F64(UNCERTAIN_RAW) {
                        Err(ItemError::Indeterminate("偽: 応答が来ませんでした".into()))
                    } else if item.value == Value::F64(FAIL_RAW)
                        || item.value == Value::F64(SLOW_FAIL_RAW)
                    {
                        Err(ItemError::Device(DeviceError::new(
                            2,
                            "偽: 機器が断りました",
                        )))
                    } else {
                        Ok(())
                    }
                })
                .collect())
        })
    }

    fn disconnect(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct Env {
    pool: sqlx::SqlitePool,
    manager: Arc<CollectorManager>,
    seen: Arc<Mutex<Vec<Value>>>,
    clock: Arc<ManualClock>,
    api_keys: ApiKeysService,
    write_audit: WriteAuditService,
    write_control: WriteControl,
    conn_id: i64,
    /// 生存信号のタグ(`40020`、u16、スケーリングなし)。
    hb_tag_id: i64,
    /// 通常のタグ(`40030`、u16)。
    normal_tag_id: i64,
    _dir: tempfile::TempDir,
}

impl Env {
    fn deps(&self) -> WriteDeps<'_> {
        WriteDeps {
            manager: &self.manager,
            collection_controller: None,
            write_audit: &self.write_audit,
            write_control: &self.write_control,
        }
    }

    fn seen_count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn name(&self, tag_id: i64) -> String {
        super::catalog_entry_by_id(&self.manager, tag_id)
            .unwrap()
            .external_name
    }

    async fn commit(&self) {
        self.manager
            .commit_catalog(
                &banto_collect::RegistrySnapshot::load(&self.pool)
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
    }

    async fn start_session(&self) {
        let conn = self
            .manager
            .plc_connections()
            .get(self.conn_id)
            .await
            .unwrap();
        let handle = self.manager.sessions().ensure_connection(&conn).unwrap();
        Self::wait_connected(&handle).await;
    }

    /// セッションは裏で接続するので、つながるまで待つ(未接続の間の書込みは断られる)。
    async fn wait_connected(handle: &banto_broker::BrokerHandle) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while handle.read(Vec::new()).await.is_err() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "session never connected"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// 追加権限のない新方式のキーを発行する。
    async fn key(&self, name: &str) -> ApiKeyContext {
        let issued = self.api_keys.issue(name, vec![], None).await.unwrap();
        ApiKeyContext {
            id: issued.id,
            name: issued.name,
            prefix: issued.prefix,
            scopes: issued.scopes,
            mode: Some(banto_api_keys::ApiKeyMode::Published),
            last_used_at_ms: None,
        }
    }

    async fn write(&self, ctx: &ApiKeyContext, tag_id: i64, value: f64) -> super::WriteOutcome {
        execute_write(
            &self.deps(),
            WritePrincipal::ApiKey {
                ctx,
                channel: ExternalChannel::Rest,
            },
            &self.name(tag_id),
            Some(RequestedValue::Num(value)),
            &WriteMeta::default(),
        )
        .await
    }

    /// 窓を空けてから書く(1 秒ごとの生存信号に相当)。
    async fn beat(&self, ctx: &ApiKeyContext, value: f64) -> super::WriteOutcome {
        self.clock.advance(Duration::from_secs(1));
        self.write(ctx, self.hb_tag_id, value).await
    }

    /// 監査の行(id 順): (action, result, detail)。
    async fn rows(&self) -> Vec<(String, String, Option<String>)> {
        sqlx::query_as("SELECT action, result, detail FROM hub_write_audit ORDER BY id")
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    async fn tripped(&self, key_id: i64) -> bool {
        let at: Option<String> = sqlx::query_scalar("SELECT tripped_at FROM api_keys WHERE id = ?")
            .bind(key_id)
            .fetch_one(&self.pool)
            .await
            .unwrap();
        at.is_some()
    }
}

async fn env() -> Env {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = DriverRegistry::new();
    registry
        .register(DriverEntry::session(Arc::new(RecordingDriver {
            inner: FakePlcDriver::new("modbus-tcp"),
            seen: Arc::clone(&seen),
        })))
        .unwrap();
    crate::host_provided::register_host_provided(&mut registry).unwrap();
    let pool = crate::db::migrate_memory().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(CollectorManager::new(
        pool.clone(),
        dir.path().join("data"),
        Arc::new(banto_tstore::SystemClock),
        banto_collect::CollectorOptions::default(),
        Arc::new(HubSessions::new(
            banto_broker::BackoffConfig::default(),
            HubDrivers::new(Arc::new(registry)),
        )),
        Arc::new(BrokerSimRegistry::new()),
        Arc::new(crate::computed::ComputedEngine::new(Arc::new(
            crate::computed::ServerTagStore::new(),
        ))),
    ));
    let conn = manager
        .plc_connections()
        .create(PlcConnectionInput {
            name: "line".to_string(),
            protocol: "modbus-tcp".to_string(),
            host: "127.0.0.1".to_string(),
            port: 502,
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "high_low".to_string(),
            cpu_type: None,
            database: None,
            username: None,
            secrets: Default::default(),
            settings: None,
        })
        .await
        .unwrap();
    let group = CollectionGroupService::new(pool.clone())
        .create(CollectionGroupInput {
            name: "g".into(),
            plc_connection_id: conn.id,
            period_ms: 1_000,
            enabled: true,
            default_writable: true,
            query_sql: None,
        })
        .await
        .unwrap();
    let tag = |name: &str, address: &str, write_kind: &str| TagInput {
        comment: None,
        name: name.into(),
        collection_group_id: group.id,
        address: address.into(),
        data_type: "u16".into(),
        string_length: None,
        string_encoding: "utf8".into(),
        raw_lo: None,
        raw_hi: None,
        eng_lo: None,
        eng_hi: None,
        unit: None,
        decimals: 0,
        enabled: true,
        writable: true,
        write_kind: Some(write_kind.into()),
        tag_kind: "plc".into(),
        expression: None,
        retain: false,
        expected_revision: None,
    };
    let tags = TagService::new(pool.clone());
    let hb = tags
        .create(tag("alive", "40020", "heartbeat"))
        .await
        .unwrap();
    let normal = tags.create(tag("level", "40030", "normal")).await.unwrap();
    let clock = Arc::new(ManualClock::default());
    let env = Env {
        pool: pool.clone(),
        manager,
        seen,
        clock: clock.clone(),
        api_keys: ApiKeysService::new(pool.clone()),
        write_audit: WriteAuditService::new(pool.clone())
            .with_heartbeats(HeartbeatRegistry::with_clock(clock)),
        write_control: WriteControl::new(true),
        conn_id: conn.id,
        hb_tag_id: hb.id,
        normal_tag_id: normal.id,
        _dir: dir,
    };
    env.commit().await;
    env.start_session().await;
    env
}

fn reason(detail: &Option<String>) -> serde_json::Value {
    let detail: serde_json::Value = serde_json::from_str(detail.as_deref().unwrap()).unwrap();
    detail["reason"].clone()
}

/// 成功の 2 回目以降は行が増えない。最初・回復・書き手の変化だけ 1 行(`reason`)、
/// 失敗・不確かは 1 件ずつ行が残り、状態の `lastFailure`・`consecutiveFailures` が進む。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_audits_only_milestones_and_failures() {
    let env = env().await;
    let k1 = env.key("scada-1").await;
    let k2 = env.key("scada-2").await;

    let first = env.beat(&k1, 1.0).await;
    assert!(first.result.is_ok());
    assert!(first.audit_id.is_some(), "the first success leaves a row");
    for v in 2..=4 {
        let outcome = env.beat(&k1, f64::from(v)).await;
        assert!(outcome.result.is_ok());
        assert_eq!(outcome.audit_id, None, "later successes leave no row");
    }
    let rows = env.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].0.as_str(), rows[0].1.as_str()),
        ("heartbeat", "ok")
    );
    assert_eq!(reason(&rows[0].2), "first");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(rows[0].2.as_deref().unwrap()).unwrap()["target"],
        "plc"
    );

    let failed = env.beat(&k1, FAIL_RAW).await;
    assert!(matches!(failed.result, Err(WriteRejection::WriteFailed(_))));
    assert!(failed.audit_id.is_some(), "a failure leaves a row");
    let uncertain = env.beat(&k1, UNCERTAIN_RAW).await;
    assert!(matches!(
        uncertain.result,
        Err(WriteRejection::WriteUncertain(_))
    ));
    let snap = env.write_audit.heartbeats().snapshot(env.hb_tag_id);
    assert_eq!(snap.consecutive_failures, 2);
    assert_eq!(snap.ok_count, 4);
    assert_eq!(snap.last_failure.as_ref().unwrap().result, "uncertain");
    assert_eq!(snap.last_value, Some(4.0));

    assert!(env.beat(&k1, 5.0).await.audit_id.is_some(), "recovered");
    assert!(env.beat(&k1, 6.0).await.audit_id.is_none());
    assert!(
        env.beat(&k2, 7.0).await.audit_id.is_some(),
        "writer_changed"
    );
    assert!(env.beat(&k2, FAIL_RAW).await.audit_id.is_some());
    assert!(
        env.beat(&k1, 8.0).await.audit_id.is_some(),
        "recovered,writer_changed"
    );
    assert!(env.beat(&k1, 9.0).await.audit_id.is_none());

    let rows = env.rows().await;
    let summary: Vec<(String, String)> = rows
        .iter()
        .map(|(action, result, _)| (action.clone(), result.clone()))
        .collect();
    let hb = |result: &str| ("heartbeat".to_string(), result.to_string());
    assert_eq!(
        summary,
        vec![
            hb("ok"),
            hb("failed"),
            hb("uncertain"),
            hb("ok"),
            hb("ok"),
            hb("failed"),
            hb("ok"),
        ]
    );
    assert_eq!(reason(&rows[3].2), "recovered");
    assert_eq!(reason(&rows[4].2), "writer_changed");
    let changed: serde_json::Value = serde_json::from_str(rows[4].2.as_deref().unwrap()).unwrap();
    assert_eq!(changed["previous_api_key_id"], k1.id);
    assert_eq!(reason(&rows[6].2), "recovered,writer_changed");
    let failed_detail: serde_json::Value =
        serde_json::from_str(rows[1].2.as_deref().unwrap()).unwrap();
    assert_eq!(failed_detail["target"], "plc");
    assert!(failed_detail["detail"].is_string(), "{failed_detail}");

    let snap = env.write_audit.heartbeats().snapshot(env.hb_tag_id);
    assert_eq!(snap.ok_count, 9);
    assert_eq!(snap.consecutive_failures, 0);
    assert_eq!(snap.writer.unwrap().api_key_id, k1.id);
    assert_eq!(snap.last_value, Some(9.0));
    assert_eq!(snap.last_failure.unwrap().result, "failed");
    assert_eq!(env.seen_count(), 12);
}

/// 1 秒ごとに 200 回書いても断られない(通常の書込みには頻度の上限が無い)。1 秒に 3 回目は 429・
/// 拒否の表の `rate_limited`。キーは止めない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_has_its_own_limit_of_two_per_second() {
    let env = env().await;
    let k = env.key("scada").await;
    for v in 0..200 {
        let outcome = env.beat(&k, f64::from(v)).await;
        assert!(outcome.result.is_ok(), "write {v}: {:?}", outcome.result);
    }
    // 窓の中の 2 回目までは通る。
    assert!(env.write(&k, env.hb_tag_id, 200.0).await.result.is_ok());
    let third = env.write(&k, env.hb_tag_id, 201.0).await;
    assert_eq!(third.result, Err(WriteRejection::RateLimited));
    assert_eq!(third.audit_id, None);
    assert!(!env.tripped(k.id).await, "the key is not tripped");
    env.write_audit.write_pending().await.unwrap();
    let rows = env.rows().await;
    assert_eq!(rows.len(), 2, "first + rate_limited: {rows:?}");
    assert_eq!(
        (rows[1].0.as_str(), rows[1].1.as_str(), rows[1].2.as_deref()),
        ("write", "rejected", Some("rate_limited"))
    );
    assert_eq!(env.seen_count(), 201);
    // 同じキーは枠が空けばまた書ける(1 秒進める)。
    env.clock.advance(Duration::from_secs(1));
    assert!(env.write(&k, env.hb_tag_id, 202.0).await.result.is_ok());
    // 通常のタグは、別のキーで今すぐ書ける。
    let other = env.key("other").await;
    assert!(env
        .write(&other, env.normal_tag_id, 1.0)
        .await
        .result
        .is_ok());
}

/// 通常のタグには頻度の上限が無い: 同じタグへ API キーで 150 回続けて書いても全部通り、
/// キーは止まらず、拒否の行も残らない。タグを変えて 40 タグ続けても同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_normal_tag_has_no_frequency_limit() {
    let env = env().await;
    let k = env.key("scada").await;
    for v in 0..150 {
        let outcome = env.write(&k, env.normal_tag_id, f64::from(v)).await;
        assert!(outcome.result.is_ok(), "write {v}: {:?}", outcome.result);
    }
    assert!(!env.tripped(k.id).await, "the key is not tripped");
    env.write_audit.write_pending().await.unwrap();
    let rejected = env
        .rows()
        .await
        .into_iter()
        .filter(|(_, result, _)| result == "rejected")
        .count();
    assert_eq!(rejected, 0);
}

/// 同じタグに同時に 3 件の正しい要求が来ても、PLC へ送るのは 2 件まで。残りは 429 で
/// 監査に残る(確かめと枠の確保が 1 つの区間、§5)。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeat_concurrent_requests_never_exceed_the_limit() {
    let env = env().await;
    let k = env.key("scada").await;
    env.clock.advance(Duration::from_secs(1));
    let (a, b, c) = tokio::join!(
        env.write(&k, env.hb_tag_id, 1.0),
        env.write(&k, env.hb_tag_id, 2.0),
        env.write(&k, env.hb_tag_id, 3.0),
    );
    let results = [a.result, b.result, c.result];
    let ok = results.iter().filter(|r| r.is_ok()).count();
    let limited = results
        .iter()
        .filter(|r| **r == Err(WriteRejection::RateLimited))
        .count();
    assert_eq!((ok, limited), (2, 1), "{results:?}");
    assert_eq!(env.seen_count(), 2, "only two reached the PLC");
    assert!(!env.tripped(k.id).await, "the key is not tripped");
    env.write_audit.write_pending().await.unwrap();
    let limited_rows = env
        .rows()
        .await
        .into_iter()
        .filter(|(_, result, detail)| {
            result == "rejected" && detail.as_deref() == Some("rate_limited")
        })
        .count();
    assert_eq!(limited_rows, 1);
}

/// 関門 5(受付が無効)は生存信号でも毎回 `suppressed_disabled` を 1 行(U2)。関門 3・
/// スコープの拒否は今どおり残り、値の型の不一致(関門 7)は行も状態も変えない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_gate_refusals_are_audited_as_before() {
    let env = env().await;
    let k = env.key("scada").await;
    env.write_control.disable();
    for v in 0..2 {
        let outcome = env.beat(&k, f64::from(v)).await;
        assert_eq!(outcome.result, Err(WriteRejection::WritesDisabled));
    }
    let rows = env.rows().await;
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|(action, result, _)| action == "write" && result == "suppressed_disabled"));
    env.write_control.enable();

    // 関門 7 の型の不一致(数値のタグに bool)は書く前に断る: 行も状態も変えない。
    env.clock.advance(Duration::from_secs(1));
    let wrong_type = execute_write(
        &env.deps(),
        WritePrincipal::ApiKey {
            ctx: &k,
            channel: ExternalChannel::Rest,
        },
        &env.name(env.hb_tag_id),
        Some(RequestedValue::Bool(true)),
        &WriteMeta::default(),
    )
    .await;
    assert!(matches!(
        wrong_type.result,
        Err(WriteRejection::UnsupportedValueType(_))
    ));
    assert_eq!(env.rows().await.len(), 2);
    assert_eq!(
        env.write_audit.heartbeats().snapshot(env.hb_tag_id),
        crate::heartbeat::HeartbeatSnapshot::default()
    );

    // 型の範囲外は(通常の書込みと同じく)送る段で断られ、失敗として 1 行残る。
    let out_of_range = env.beat(&k, 70_000.0).await;
    assert!(matches!(
        out_of_range.result,
        Err(WriteRejection::ValueOutOfRange(_))
    ));
    let rows = env.rows().await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(
        (rows[2].0.as_str(), rows[2].1.as_str()),
        ("heartbeat", "failed")
    );
    let snap = env.write_audit.heartbeats().snapshot(env.hb_tag_id);
    assert_eq!((snap.ok_count, snap.consecutive_failures), (0, 1));

    sqlx::query("UPDATE tags SET enabled = 0 WHERE id = ?")
        .bind(env.hb_tag_id)
        .execute(&env.pool)
        .await
        .unwrap();
    env.commit().await;
    let disabled = env.beat(&k, 1.0).await;
    assert_eq!(disabled.result, Err(WriteRejection::TagDisabled));
    super::record_missing_write_scope(
        &env.manager,
        &env.write_audit,
        &k,
        ExternalChannel::Rest,
        "line.g.unknown",
        &WriteMeta::default(),
    );
    env.write_audit.write_pending().await.unwrap();
    let rejected: Vec<String> = env
        .rows()
        .await
        .into_iter()
        .filter(|(_, result, _)| result == "rejected")
        .filter_map(|(_, _, detail)| detail)
        .collect();
    assert!(
        rejected.iter().any(|d| d.contains("tag_disabled")),
        "{rejected:?}"
    );
    assert!(
        rejected.iter().any(|d| d.contains("missing_write_scope")),
        "{rejected:?}"
    );
    assert_eq!(env.seen_count(), 0);
}

/// まとめ書きと管理画面の手動書込みは、生存信号のタグでも通常どおり 1 件ずつ監査される。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_tag_batch_and_admin_ui_writes_stay_normal() {
    let env = env().await;
    let k = env.key("scada").await;
    for v in 0..2 {
        let outcomes = execute_write_batch(
            &env.deps(),
            &k,
            ExternalChannel::Rest,
            vec![(
                env.name(env.hb_tag_id),
                Some(RequestedValue::Num(f64::from(v))),
            )],
        )
        .await;
        assert!(outcomes[0].result.is_ok(), "{outcomes:?}");
    }
    let actor = AuditActor {
        username: "editor1".to_string(),
        id: Some(2),
        uid: None,
        role: "editor".to_string(),
        kind: "account".to_string(),
    };
    let target = admin_write_target(&env.deps(), env.hb_tag_id)
        .await
        .unwrap()
        .target;
    for v in 0..2 {
        let outcome = execute_write(
            &env.deps(),
            WritePrincipal::AdminUi {
                actor: &actor,
                expected_target: &target,
            },
            &env.name(env.hb_tag_id),
            Some(RequestedValue::Num(f64::from(v))),
            &WriteMeta::default(),
        )
        .await;
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert!(outcome.audit_id.is_some());
    }
    let rows = env.rows().await;
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert!(rows
        .iter()
        .all(|(action, result, _)| action == "write" && result == "ok"));
    assert_eq!(
        env.write_audit
            .heartbeats()
            .snapshot(env.hb_tag_id)
            .ok_count,
        0,
        "normal writes do not touch the heartbeat state"
    );
}

impl Env {
    /// 接続の模擬を切り替え、catalog に反映し、本物の反映と同じくセッションを作り直す(Hub は
    /// 再起動しない)。生存信号の書込みは broker の指紋を確かめる(PR #1524 のレビュー P2)ので、
    /// 模擬なら値の層のシミュレータ(`SimDevice`)のセッション、実機なら偽の Modbus の
    /// セッションにする。
    async fn set_simulation(&self, simulation: bool) {
        self.update_simulation_row(simulation).await;
        self.manager.sessions().stop_and_join(self.conn_id).await;
        if simulation {
            let conn = self
                .manager
                .plc_connections()
                .get(self.conn_id)
                .await
                .unwrap();
            let handle = self
                .manager
                .sessions()
                .ensure_simulated_connection(
                    &conn,
                    banto_tags::settings_to_api(&conn.settings),
                    banto_broker::SimDevice::new(),
                )
                .unwrap();
            Self::wait_connected(&handle).await;
        } else {
            self.start_session().await;
        }
    }

    /// 接続の行の `simulation` だけを変えて catalog に反映する(セッションは作り直さない)。
    async fn update_simulation_row(&self, simulation: bool) {
        self.manager
            .plc_connections()
            .update(
                self.conn_id,
                PlcConnectionInput {
                    name: "line".to_string(),
                    protocol: "modbus-tcp".to_string(),
                    host: "127.0.0.1".to_string(),
                    port: 502,
                    unit_id: 1,
                    enabled: true,
                    simulation,
                    word_order: "high_low".to_string(),
                    cpu_type: None,
                    database: None,
                    username: None,
                    secrets: Default::default(),
                    settings: None,
                },
            )
            .await
            .unwrap();
        self.commit().await;
    }

    /// `GET /api/heartbeats` と同じ読み方(今の書込み先と同じ世代だけ)。
    async fn current_snapshot(&self) -> crate::heartbeat::HeartbeatSnapshot {
        let current = super::heartbeat_current_target(&self.manager, None, self.hb_tag_id).await;
        self.write_audit
            .heartbeats()
            .snapshot_for(self.hb_tag_id, current.as_ref())
    }
}

/// PR #1524 のレビュー P2: 状態は書込み先にひも付く。シミュレータへ書いた後、Hub を再起動せずに
/// 実機へ戻すと、まだ書いていない間は前の成功を見せない(`lastOkAt` が null・`okCount` が 0)。
/// 次の成功は `reason=first`・`target_changed: true` の行で、状態は新しい書込み先のものになる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_state_starts_over_when_the_write_target_changes() {
    let env = env().await;
    let k = env.key("scada").await;
    env.set_simulation(true).await;
    let before = env.current_snapshot().await;
    assert_eq!(before.target, Some("simulator"));
    assert_eq!((before.last_ok_at.as_deref(), before.ok_count), (None, 0));

    for value in [1.0, 2.0] {
        let outcome = env.beat(&k, value).await;
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    }
    // シミュレータは偽の機器の `FAIL_RAW` を断らないので、範囲外の値(u16)で失敗させる。
    assert!(env.beat(&k, 70_000.0).await.audit_id.is_some());
    let on_sim = env.current_snapshot().await;
    assert_eq!(on_sim.target, Some("simulator"));
    assert_eq!((on_sim.ok_count, on_sim.consecutive_failures), (2, 1));
    assert!(on_sim.last_ok_at.is_some());

    // 実機へ戻した(まだ書いていない): 前の成功・失敗を見せない。
    env.set_simulation(false).await;
    let switched = env.current_snapshot().await;
    assert_eq!(switched.target, Some("plc"));
    assert_eq!(switched.last_ok_at, None);
    assert_eq!(switched.first_ok_at, None);
    assert_eq!(switched.ok_count, 0);
    assert_eq!(switched.consecutive_failures, 0);
    assert!(switched.last_failure.is_none());
    assert!(switched.writer.is_none());
    assert_eq!(switched.last_value, None);

    // 実機への最初の成功が節目(first + target_changed)、次の成功は行を残さない。
    let first = env.beat(&k, 3.0).await;
    assert!(first.result.is_ok(), "{:?}", first.result);
    assert!(first.audit_id.is_some());
    assert!(env.beat(&k, 4.0).await.audit_id.is_none());
    let rows = env.rows().await;
    let last: serde_json::Value =
        serde_json::from_str(rows.last().unwrap().2.as_deref().unwrap()).unwrap();
    assert_eq!(last["reason"], "first");
    assert_eq!(last["target_changed"], true);
    assert_eq!(last["target"], "plc");
    let sim_first: serde_json::Value = serde_json::from_str(rows[0].2.as_deref().unwrap()).unwrap();
    assert_eq!(sim_first["reason"], "first");
    assert_eq!(sim_first["target"], "simulator");
    assert!(sim_first.get("target_changed").is_none(), "{sim_first}");
    let on_plc = env.current_snapshot().await;
    assert_eq!(on_plc.target, Some("plc"));
    assert_eq!((on_plc.ok_count, on_plc.last_value), (2, Some(4.0)));
    assert!(on_plc.last_failure.is_none());
}

/// PR #1524 のレビュー P2: 実機(A)へ書いた後、書かずにシミュレータ(B)へ切り替えて実機(A)へ
/// 戻すと、識別子のハッシュは A に戻るが世代は進んでいるので、前の成功を見せない。次の成功で
/// 空から始まる(`reason=first`・`target_changed: true`)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_state_is_empty_after_switching_away_and_back_without_a_write() {
    let env = env().await;
    let k = env.key("scada").await;
    assert!(env.beat(&k, 1.0).await.result.is_ok());
    let on_plc = env.current_snapshot().await;
    assert_eq!((on_plc.target, on_plc.ok_count), (Some("plc"), 1));
    assert!(on_plc.last_ok_at.is_some());

    env.set_simulation(true).await;
    env.set_simulation(false).await;
    let back = env.current_snapshot().await;
    assert_eq!(back.target, Some("plc"));
    assert_eq!((back.last_ok_at.as_deref(), back.ok_count), (None, 0));
    assert!(back.writer.is_none());
    assert_eq!(back.last_value, None);

    let first = env.beat(&k, 2.0).await;
    assert!(first.result.is_ok(), "{:?}", first.result);
    assert!(first.audit_id.is_some());
    let rows = env.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(reason(&rows[1].2), "first");
    let last: serde_json::Value = serde_json::from_str(rows[1].2.as_deref().unwrap()).unwrap();
    assert_eq!(last["target_changed"], true);
    assert_eq!(last["target"], "plc");
    let after = env.current_snapshot().await;
    assert_eq!((after.ok_count, after.last_value), (1, Some(2.0)));
    assert!(after.last_ok_at.is_some());
}

/// PR #1524 のレビュー P2: 切り替えの前に始まった書込みは、終わったときに切り替えの後の状態を
/// 書き換えない。成功なら行も残さず、失敗なら(実際に失敗した書込みなので)失敗の行だけ残す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_result_of_a_write_started_before_a_switch_is_ignored() {
    let env = env().await;
    let k = env.key("scada").await;
    assert!(env.beat(&k, 1.0).await.result.is_ok());
    let before = env.write_audit.heartbeats().snapshot(env.hb_tag_id);

    for (value, failed) in [(SLOW_OK_RAW, false), (SLOW_FAIL_RAW, true)] {
        let (outcome, ()) = tokio::join!(env.beat(&k, value), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            env.manager.advance_write_target_epoch();
        });
        assert_eq!(outcome.result.is_err(), failed, "{:?}", outcome.result);
        assert_eq!(
            outcome.audit_id.is_some(),
            failed,
            "only the failure leaves a row"
        );
        let now = env.write_audit.heartbeats().snapshot(env.hb_tag_id);
        assert_eq!(
            now,
            HeartbeatSnapshot {
                seconds_since_last_ok: now.seconds_since_last_ok,
                ..before.clone()
            },
            "a stale result leaves the state as it was"
        );
        let current = env.current_snapshot().await;
        assert_eq!((current.last_ok_at, current.ok_count), (None, 0));
        assert!(current.last_failure.is_none());
    }
    let rows = env.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[1].0.as_str(), rows[1].1.as_str()),
        ("heartbeat", "failed")
    );
}

/// PR #1524 のレビュー P2: `GET /api/heartbeats` が書込み先を DB から読んでいる間に切り替えが
/// A → B → A と済んでも(設定は A のまま、世代だけ進む)、読む前の古い世代と A の設定を組に
/// しない。読み直して今の世代の組にするので、前の成功は見せない。切り替えが続いて読み直しの
/// 上限を超えたら、書込み先は無し(状態を見せない)。読む前の切り替えは
/// `heartbeat_state_is_empty_after_switching_away_and_back_without_a_write` が確かめる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_state_is_empty_when_the_target_switches_during_the_read() {
    let env = env().await;
    let k = env.key("scada").await;
    assert!(env.beat(&k, 1.0).await.result.is_ok());
    let stored_generation = env.manager.write_target_epoch();
    assert_eq!(env.current_snapshot().await.ok_count, 1);

    // 1 回目の読みの後で A → B → A(世代が 2 つ進む)。2 回目は切り替えなし。
    let mut calls = 0;
    let current = super::heartbeat_current_target_with(&env.manager, None, env.hb_tag_id, || {
        calls += 1;
        if calls == 1 {
            env.manager.advance_write_target_epoch();
            env.manager.advance_write_target_epoch();
        }
    })
    .await
    .expect("the second read is stable");
    assert_eq!(calls, 2, "re-read once after the switch");
    assert_eq!(current.generation, stored_generation + 2);
    let snap = env
        .write_audit
        .heartbeats()
        .snapshot_for(env.hb_tag_id, Some(&current));
    assert_eq!(snap.target, Some("plc"));
    assert_eq!((snap.last_ok_at.as_deref(), snap.ok_count), (None, 0));
    assert!(snap.writer.is_none());

    // 読むたびに切り替わり続けたら、上限の回数で諦めて書込み先は無し。
    let mut calls = 0;
    let none = super::heartbeat_current_target_with(&env.manager, None, env.hb_tag_id, || {
        calls += 1;
        env.manager.advance_write_target_epoch();
    })
    .await;
    assert!(none.is_none(), "{none:?}");
    assert_eq!(calls, 3);
    assert_eq!(
        env.write_audit
            .heartbeats()
            .snapshot_for(env.hb_tag_id, none.as_ref()),
        HeartbeatSnapshot::default()
    );
}

/// PR #1524 のレビュー P2: 運転のモードも試行の中で読む。読んでいる間に「通常 → 全模擬」へ
/// 切り替わった(本物と同じく世代が進む)ら、読み直した試行は新しいモードで書込み先を作り、
/// 古いモードで作った `plc` を新しい世代で返さない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_target_rereads_the_run_mode_when_it_switches_during_the_read() {
    let env = env().await;
    let controller = Arc::new(crate::controller::CollectionController::new(Arc::clone(
        &env.manager,
    )));
    controller
        .set_mode(crate::controller::RunMode::Configured)
        .await
        .unwrap();
    let before = env.manager.write_target_epoch();

    let mut calls = 0;
    let current = super::heartbeat_current_target_with(
        &env.manager,
        Some(controller.as_ref()),
        env.hb_tag_id,
        || {
            calls += 1;
            if calls == 1 {
                // 停止中なのでその場で切り替わる(`set_mode_locked` が世代を進める)。
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current()
                        .block_on(controller.set_mode(crate::controller::RunMode::AllSimulation))
                })
                .unwrap();
            }
        },
    )
    .await
    .expect("the second read is stable");
    assert_eq!(calls, 2, "re-read once after the mode switch");
    assert!(current.generation > before);
    assert_eq!(current.kind, Some("simulator"), "{current:?}");
}

/// PR #1524 のレビュー P2: 動いている接続のホストを変えて設定の反映に失敗すると、catalog と
/// broker のセッションは前の設定に戻り、DB には新しい設定が残る。その状態で生存信号を書いても、
/// DB の設定(状態をひも付ける書込み先)と生きているセッションの指紋が違うので送らない
/// (409 `write_target_changed`)。`heartbeat` の `failed` の行に不一致の理由が残り、DB の書込み先の
/// 状態に成功は入らない(失敗として数える)。セッションを DB の設定で作り直せば、次の成功が
/// その書込み先の最初の成功になる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_is_refused_when_the_live_session_is_not_the_db_target() {
    let env = env().await;
    let k = env.key("scada").await;
    assert!(env.beat(&k, 1.0).await.result.is_ok());
    let sent = env.seen_count();

    // 反映に失敗した後と同じ: DB の行だけが新しいホスト(catalog とセッションは前のまま)。
    sqlx::query(
        "UPDATE plc_connections SET settings = json_set(settings, '$.host', '10.0.0.9') \
         WHERE id = ?",
    )
    .bind(env.conn_id)
    .execute(&env.pool)
    .await
    .unwrap();

    let refused = env.beat(&k, 2.0).await;
    assert!(
        matches!(refused.result, Err(WriteRejection::WriteTargetChanged(_))),
        "{:?}",
        refused.result
    );
    assert!(refused.audit_id.is_some(), "the refusal leaves a row");
    assert_eq!(env.seen_count(), sent, "nothing reached the old device");
    let rows = env.rows().await;
    let last = rows.last().unwrap();
    assert_eq!((last.0.as_str(), last.1.as_str()), ("heartbeat", "failed"));
    let detail: serde_json::Value = serde_json::from_str(last.2.as_deref().unwrap()).unwrap();
    assert_eq!(detail["target"], "plc");
    assert!(detail["detail"].is_string(), "{detail}");

    let current = env.current_snapshot().await;
    assert_eq!(current.target, Some("plc"));
    assert_eq!((current.last_ok_at.as_deref(), current.ok_count), (None, 0));
    assert_eq!(current.consecutive_failures, 1);
    assert_eq!(current.last_failure.as_ref().unwrap().result, "failed");
    assert_eq!(current.last_value, None);

    // セッションを DB の設定で作り直すと書ける(この書込み先の最初の成功)。
    env.manager.sessions().stop_and_join(env.conn_id).await;
    env.start_session().await;
    let recovered = env.beat(&k, 3.0).await;
    assert!(recovered.result.is_ok(), "{:?}", recovered.result);
    let current = env.current_snapshot().await;
    assert_eq!((current.ok_count, current.last_value), (1, Some(3.0)));
    assert_eq!(current.consecutive_failures, 0);
}

/// PR #1524 のレビュー P2(write_path.rs の書込み先の照合): 生存信号のタグの番地を変えて設定の
/// 反映に失敗すると、catalog は前の番地に戻り、DB には新しい番地が残る。送るのは catalog の
/// 番地なので、そのまま書くと「前の番地へ書いた成功」が新しい番地の書込み先の状態に入って
/// しまう。送るのに使う一組(DB)と catalog が揃っていなければ送らず(409
/// `write_target_changed`)、新しい番地の書込み先の失敗として数える。前の番地の成功も今の
/// 状態としては見せない。反映し直せば、次の成功がその書込み先の最初の成功になる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_is_refused_when_the_tag_row_is_not_the_applied_catalog() {
    let env = env().await;
    let k = env.key("scada").await;
    assert!(env.beat(&k, 1.0).await.result.is_ok());
    assert_eq!(env.current_snapshot().await.ok_count, 1);
    let sent = env.seen_count();

    // 反映に失敗した後と同じ: DB の行だけが新しい番地(catalog とセッションは前のまま)。
    sqlx::query("UPDATE tags SET address = '40021', revision = revision + 1 WHERE id = ?")
        .bind(env.hb_tag_id)
        .execute(&env.pool)
        .await
        .unwrap();
    assert_eq!(
        super::catalog_entry_by_id(&env.manager, env.hb_tag_id)
            .unwrap()
            .address,
        "40020",
        "the catalog still has the old address"
    );

    // 前の番地の成功は、新しい番地の書込み先の状態としては見せない。
    let before = env.current_snapshot().await;
    assert_eq!((before.last_ok_at.as_deref(), before.ok_count), (None, 0));

    let refused = env.beat(&k, 2.0).await;
    assert!(
        matches!(refused.result, Err(WriteRejection::WriteTargetChanged(_))),
        "{:?}",
        refused.result
    );
    assert!(refused.audit_id.is_some(), "the refusal leaves a row");
    assert_eq!(env.seen_count(), sent, "nothing reached the old address");
    let rows = env.rows().await;
    let last = rows.last().unwrap();
    assert_eq!((last.0.as_str(), last.1.as_str()), ("heartbeat", "failed"));
    let current = env.current_snapshot().await;
    assert_eq!((current.last_ok_at.as_deref(), current.ok_count), (None, 0));
    assert_eq!(current.consecutive_failures, 1);
    assert_eq!(current.last_value, None);

    // 反映し直すと(catalog が DB の番地になる)書ける。新しい書込み先の最初の成功。
    env.commit().await;
    let recovered = env.beat(&k, 3.0).await;
    assert!(recovered.result.is_ok(), "{:?}", recovered.result);
    assert_eq!(env.seen_count(), sent + 1);
    let current = env.current_snapshot().await;
    assert_eq!((current.ok_count, current.last_value), (1, Some(3.0)));
    assert_eq!(current.consecutive_failures, 0);
    let rows = env.rows().await;
    assert_eq!(reason(&rows.last().unwrap().2), "first");
}

/// PR #1524 のレビュー P2: catalog に無い欄(スケーリング)は送るときも DB のタグの行から取る
/// ので、DB だけが変わった状態で書いても、送った中身と状態をひも付ける書込み先(DB の行)は
/// 同じ。送り、成功はその書込み先(前の成功とは別の書込み先)の最初の成功になる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_takes_fields_outside_the_catalog_from_the_same_db_row_it_binds_to() {
    let env = env().await;
    let k = env.key("scada").await;
    assert!(env.beat(&k, 1.0).await.result.is_ok());

    sqlx::query(
        "UPDATE tags SET raw_lo = 0, raw_hi = 100, eng_lo = 0, eng_hi = 10, \
         revision = revision + 1 WHERE id = ?",
    )
    .bind(env.hb_tag_id)
    .execute(&env.pool)
    .await
    .unwrap();
    assert_eq!(env.current_snapshot().await.ok_count, 0);

    let ok = env.beat(&k, 2.0).await;
    assert!(ok.result.is_ok(), "{:?}", ok.result);
    assert_eq!(
        env.seen.lock().unwrap().last().cloned(),
        Some(Value::F64(20.0)),
        "the scaling of the DB row is what was sent"
    );
    let current = env.current_snapshot().await;
    assert_eq!((current.ok_count, current.last_value), (1, Some(2.0)));
    assert_eq!(reason(&env.rows().await.last().unwrap().2), "first");
}

// #1525: 生存信号と同じ偽セッションで、API キーの通常書き込みとまとめ書きも確かめる。
impl Env {
    async fn pair(&self, key: &ApiKeyContext) -> Vec<super::BatchEntryOutcome> {
        execute_write_batch(
            &self.deps(),
            key,
            ExternalChannel::Rest,
            [self.normal_tag_id, self.hb_tag_id]
                .into_iter()
                .map(|id| (self.name(id), Some(RequestedValue::Num(2.0))))
                .collect(),
        )
        .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_api_writes_reject_unapplied_tags_before_batch_commit() {
    for change in [
        "UPDATE tags SET address = '40040' WHERE id = ?",
        "UPDATE tags SET raw_lo = 0, raw_hi = 100, eng_lo = 0, eng_hi = 10 WHERE id = ?",
        "UPDATE tags SET write_kind = 'heartbeat' WHERE id = ?",
        "UPDATE collection_groups SET name = 'renamed' WHERE id = (SELECT collection_group_id FROM tags WHERE id = ?)",
        "DELETE FROM tags WHERE id = ?",
    ] {
        let env = env().await;
        let k = env.key("scada").await;
        sqlx::query(change).bind(env.normal_tag_id).execute(&env.pool).await.unwrap();

        let single = env.write(&k, env.normal_tag_id, 2.0).await;
        assert!(matches!(single.result, Err(WriteRejection::WriteTargetChanged(_))), "{change}: {:?}", single.result);
        assert!(single.audit_id.is_none());
        let pair = env.pair(&k).await;
        assert!(matches!(pair[0].result, Err(WriteRejection::WriteTargetChanged(_))), "{change}: {pair:?}");
        if change.starts_with("UPDATE collection_groups") {
            assert!(matches!(pair[1].result, Err(WriteRejection::WriteTargetChanged(_))));
        } else {
            assert!(matches!(pair[1].result, Err(WriteRejection::BatchAborted)));
        }
        assert_eq!(env.seen_count(), 0);
        env.write_audit.write_pending().await.unwrap();
        let rows = env.rows().await;
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|(_, result, detail)| result == "rejected" && detail.as_deref().unwrap().starts_with("write_target_changed")), "{rows:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_api_writes_check_the_live_session_for_every_item() {
    let env = env().await;
    let k = env.key("scada").await;
    sqlx::query(
        "UPDATE plc_connections SET settings = json_set(settings, '$.unit_id', 2) WHERE id = ?",
    )
    .bind(env.conn_id)
    .execute(&env.pool)
    .await
    .unwrap();
    let single = env.write(&k, env.normal_tag_id, 2.0).await;
    assert!(
        matches!(single.result, Err(WriteRejection::WriteTargetChanged(_))),
        "{:?}",
        single.result
    );
    assert!(single.audit_id.is_some());
    let pair = env.pair(&k).await;
    assert!(
        pair.iter()
            .all(|item| matches!(item.result, Err(WriteRejection::WriteTargetChanged(_)))),
        "{pair:?}"
    );
    assert_eq!(env.seen_count(), 0);
    let rows = env.rows().await;
    assert_eq!(rows.len(), 3);
    assert!(
        rows.iter()
            .all(|(action, result, _)| action == "write" && result == "failed"),
        "{rows:?}"
    );

    env.manager.sessions().stop_and_join(env.conn_id).await;
    env.start_session().await;
    let pair = env.pair(&k).await;
    assert!(pair.iter().all(|item| item.result.is_ok()), "{pair:?}");
    assert_eq!(env.seen_count(), 2);
}

/// 同じ接続で番地だけが反映された場合も、監査後に旧世代の単票・一括を送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_api_writes_refuse_a_catalog_swap_after_audit() {
    for batch in [false, true] {
        let env = env().await;
        let key = env.key("scada").await;
        let (reached, resume) =
            super::test_hooks::pause_after_verify(&format!("api:{:p}", env.manager.as_ref()));
        let change = async {
            tokio::time::timeout(Duration::from_secs(10), reached)
                .await
                .unwrap()
                .unwrap();
            sqlx::query("UPDATE tags SET address = '40040' WHERE id = ?")
                .bind(env.normal_tag_id)
                .execute(&env.pool)
                .await
                .unwrap();
            env.commit().await;
            resume.send(()).unwrap();
        };
        let write = async {
            if batch {
                let pair = env.pair(&key).await;
                assert!(
                    pair.iter().all(|item| matches!(
                        item.result,
                        Err(WriteRejection::WriteTargetChanged(_))
                    )),
                    "{pair:?}"
                );
            } else {
                let single = env.write(&key, env.normal_tag_id, 2.0).await;
                assert!(
                    matches!(single.result, Err(WriteRejection::WriteTargetChanged(_))),
                    "{:?}",
                    single.result
                );
            }
        };
        tokio::join!(change, write);
        assert_eq!(env.seen_count(), 0);
        let rows = env.rows().await;
        assert_eq!(rows.len(), if batch { 2 } else { 1 });
        assert!(rows.iter().all(|(_, result, _)| result == "failed"));
        assert!(env.write(&key, env.normal_tag_id, 3.0).await.result.is_ok());
        assert_eq!(env.seen_count(), 1);
    }
}

impl Env {
    async fn publication(&self, rest: bool, grpc: bool, mcp: bool) {
        let group = super::catalog_entry_by_id(&self.manager, self.hb_tag_id)
            .unwrap()
            .ids
            .1;
        self.manager
            .replace_group_publication(
                group,
                serde_json::from_value(
                    serde_json::json!({"rest":rest,"grpc":grpc,"mcp":mcp,"mqtt":true,"opcua":true}),
                )
                .unwrap(),
                None,
                &crate::audit::AuditActor::account("testadmin", 1, None, "admin"),
            )
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publication_hides_writes_by_channel_and_aborts_visible_batch_siblings() {
    let env = env().await;
    let group = CollectionGroupService::new(env.pool.clone())
        .create(CollectionGroupInput {
            name: "visible".into(),
            plc_connection_id: env.conn_id,
            period_ms: 1_000,
            enabled: true,
            default_writable: true,
            query_sql: None,
        })
        .await
        .unwrap();
    sqlx::query("UPDATE tags SET collection_group_id=? WHERE id=?")
        .bind(group.id)
        .bind(env.normal_tag_id)
        .execute(&env.pool)
        .await
        .unwrap();
    env.commit().await;
    let k = env.key("scada").await;
    env.publication(false, false, false).await;
    for channel in [
        ExternalChannel::Rest,
        ExternalChannel::Grpc,
        ExternalChannel::Mcp,
    ] {
        let single = execute_write(
            &env.deps(),
            WritePrincipal::ApiKey { ctx: &k, channel },
            &env.name(env.hb_tag_id),
            Some(RequestedValue::Num(2.0)),
            &WriteMeta::default(),
        )
        .await;
        assert!(matches!(single.result, Err(WriteRejection::NotFound)));
        let batch = execute_write_batch(
            &env.deps(),
            &k,
            channel,
            [env.normal_tag_id, env.hb_tag_id]
                .into_iter()
                .map(|id| (env.name(id), Some(RequestedValue::Num(2.0))))
                .collect(),
        )
        .await;
        assert!(
            matches!(batch[0].result, Err(WriteRejection::BatchAborted)),
            "{batch:?}"
        );
        assert!(matches!(batch[1].result, Err(WriteRejection::NotFound)));
    }
    assert_eq!(env.seen_count(), 0);
    env.write_audit.write_pending().await.unwrap();
    let rows = env.rows().await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(
        rows.iter().all(|(_, result, detail)| result == "rejected"
            && detail.as_deref().unwrap().starts_with("not_published")),
        "{rows:?}"
    );
    env.publication(false, true, false).await;
    let allowed = execute_write(
        &env.deps(),
        WritePrincipal::ApiKey {
            ctx: &k,
            channel: ExternalChannel::Grpc,
        },
        &env.name(env.hb_tag_id),
        Some(RequestedValue::Num(2.0)),
        &WriteMeta::default(),
    )
    .await;
    assert!(allowed.result.is_ok(), "{:?}", allowed.result);
    assert!(matches!(
        env.beat(&k, 2.0).await.result,
        Err(WriteRejection::NotFound)
    ));
    assert_eq!(env.seen_count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publication_change_after_audit_invalidates_only_queued_writes_on_that_route() {
    for kind in ["heartbeat", "single", "batch", "other_route"] {
        let env = env().await;
        let key = env.key("scada").await;
        assert!(env.beat(&key, 1.0).await.result.is_ok());
        let epoch = env.manager.write_target_epoch();
        let (reached, resume) =
            super::test_hooks::pause_after_verify(&format!("api:{:p}", env.manager.as_ref()));
        let change = async {
            tokio::time::timeout(Duration::from_secs(10), reached)
                .await
                .unwrap()
                .unwrap();
            env.publication(kind == "other_route", false, true).await;
            resume.send(()).unwrap();
        };
        let write = async {
            if kind == "batch" {
                let results = env.pair(&key).await;
                assert!(
                    results.iter().all(|item| matches!(
                        item.result,
                        Err(WriteRejection::WriteTargetChanged(_))
                    )),
                    "{results:?}"
                );
            } else {
                let out = if kind == "heartbeat" {
                    env.beat(&key, 2.0).await
                } else {
                    env.write(&key, env.normal_tag_id, 2.0).await
                };
                if kind == "other_route" {
                    assert!(out.result.is_ok());
                } else {
                    assert!(
                        matches!(out.result, Err(WriteRejection::WriteTargetChanged(_))),
                        "{:?}",
                        out.result
                    );
                }
            }
        };
        tokio::join!(change, write);
        assert_eq!(env.manager.write_target_epoch(), epoch);
        assert_eq!(env.current_snapshot().await.ok_count, 1);
        assert_eq!(env.seen_count(), if kind == "other_route" { 2 } else { 1 });
        let rows = env.rows().await;
        let failed = rows.iter().filter(|row| row.1 == "failed").count();
        assert_eq!(
            failed,
            match kind {
                "batch" => 2,
                "other_route" => 0,
                _ => 1,
            },
            "{rows:?}"
        );
        if kind == "heartbeat" {
            assert_eq!(rows.last().unwrap().0, "heartbeat");
        }
    }
}
