//! #1669(docs/hub/write-sequence-design.md): 順番書きの関門・条件・監査。実機ではなく、
//! 呼ばれた順を記録し、番地ごとに断る偽の Modbus のセッションで確かめる。1 ジョブで割り込まれ
//! ないこと・途中の世代の変化は broker の単体試験、フレームの順は host の試験にある。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use banto_driver_api::{
    BoxFuture, ConnectContext, DeviceError, DriverBase, DriverEntry, DriverRegistry, FatalError,
    ItemError, Session, SessionDriver, Settings, TagSpec, TogetherWrite, Value, WriteItem,
};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, TagInput, TagService,
};
use tokio::sync::oneshot;

use super::sequence::{
    execute_write_sequence, SequenceInvalid, SequenceReport, SequenceRequest, SequenceResult,
    SequenceState,
};
use super::{ExternalChannel, RequestedValue, WriteDeps, WriteMeta};
use crate::api_keys::{ApiKeyContext, ApiKeysService};
use crate::broker_glue::{BrokerSimRegistry, HubDrivers, HubSessions};
use crate::controller::CollectionController;
use crate::hub::CollectorManager;
use crate::test_support::FakePlcDriver;
use crate::write_audit::WriteAuditService;
use crate::write_control::WriteControl;

#[derive(Default)]
pub(super) struct Device {
    /// `R:番地` / `W:番地` を呼ばれた順に(1 回の呼び出しの分は `,` でつなぐ)。
    pub(super) calls: Vec<String>,
    pub(super) values: HashMap<String, Value>,
    pub(super) errors: HashMap<String, ItemError>,
    /// 次の読取りを、届いたと知らせてから止める。
    pub(super) hold_read: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
    /// その番地を読むか書いた時に 1 回だけ呼ぶ(応答を返す前)。
    pub(super) on_call: HashMap<String, Box<dyn FnOnce() + Send>>,
    /// 1 回の要求で書く口(#1668)の答えを、何も読み書きせずに決める。
    pub(super) together: Option<Option<TogetherWrite>>,
    /// 1 回の要求で書く口が、書込みを送ってよいと言われた後に応答を失う。
    pub(super) lose_write: bool,
}

impl Device {
    fn called(&mut self, canonical: &str) {
        if let Some(hook) = self.on_call.remove(canonical) {
            hook();
        }
    }
}

struct RecordingDriver {
    inner: FakePlcDriver,
    device: Arc<Mutex<Device>>,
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
    fn supported_kinds(&self) -> Vec<banto_driver_api::KindName> {
        self.inner.supported_kinds()
    }
}

impl SessionDriver for RecordingDriver {
    fn connect(
        &self,
        _settings: &Settings,
        _cx: ConnectContext,
    ) -> BoxFuture<'static, Result<Box<dyn Session>, FatalError>> {
        let device = Arc::clone(&self.device);
        Box::pin(async move { Ok(Box::new(RecordingSession { device }) as Box<dyn Session>) })
    }
}

struct RecordingSession {
    device: Arc<Mutex<Device>>,
}

impl Session for RecordingSession {
    fn read_batch<'a>(
        &'a mut self,
        specs: &'a [TagSpec],
    ) -> BoxFuture<'a, Result<Vec<Result<Value, ItemError>>, FatalError>> {
        let mut device = self.device.lock().unwrap();
        let results = specs
            .iter()
            .map(|spec| {
                let canonical = &spec.address.canonical;
                device.calls.push(format!("R:{canonical}"));
                match device.errors.get(canonical) {
                    Some(error) => Err(error.clone()),
                    None => Ok(device
                        .values
                        .get(canonical)
                        .cloned()
                        .unwrap_or(Value::F64(0.0))),
                }
            })
            .collect();
        for spec in specs {
            device.called(&spec.address.canonical);
        }
        let hold = device.hold_read.take();
        Box::pin(async move {
            if let Some((reached, resume)) = hold {
                let _ = reached.send(());
                let _ = resume.await;
            }
            Ok(results)
        })
    }

    fn write_batch<'a>(
        &'a mut self,
        items: &'a [WriteItem],
    ) -> BoxFuture<'a, Result<Vec<Result<(), ItemError>>, FatalError>> {
        let mut device = self.device.lock().unwrap();
        let canonical = |item: &WriteItem| item.spec.address.canonical.clone();
        let call: Vec<String> = items.iter().map(canonical).collect();
        device.calls.push(format!("W:{}", call.join(",")));
        let results = items
            .iter()
            .map(|item| match device.errors.get(&canonical(item)) {
                Some(error) => Err(error.clone()),
                None => {
                    device.values.insert(canonical(item), item.value.clone());
                    Ok(())
                }
            })
            .collect();
        for item in items {
            device.called(&item.spec.address.canonical);
        }
        Box::pin(async move { Ok(results) })
    }

    /// 書く番地を読み、送ってよいかを聞き、書く(SLMP のビットを含む組と同じ順)。
    fn write_batch_together<'a>(
        &'a mut self,
        items: &'a [WriteItem],
        may_write: &'a mut (dyn FnMut() -> bool + Send),
    ) -> BoxFuture<'a, Result<Option<TogetherWrite>, FatalError>> {
        Box::pin(async move {
            if let Some(answer) = self.device.lock().unwrap().together.clone() {
                return Ok(answer);
            }
            let specs: Vec<TagSpec> = items.iter().map(|i| i.spec.clone()).collect();
            self.read_batch(&specs).await?;
            if !may_write() {
                return Ok(Some(TogetherWrite::Held));
            }
            let results = self.write_batch(items).await?;
            if self.device.lock().unwrap().lose_write {
                return Err(FatalError::Timeout);
            }
            Ok(Some(match results.into_iter().find_map(Result::err) {
                Some(error) => TogetherWrite::Uncertain(error),
                None => TogetherWrite::Written,
            }))
        })
    }

    fn disconnect(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// 監査の行: 外部名・結果・`detail`・`correlation_id`・`operator_claim`。
pub(super) type Row = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

pub(super) struct Env {
    pub(super) pool: sqlx::SqlitePool,
    pub(super) manager: Arc<CollectorManager>,
    pub(super) device: Arc<Mutex<Device>>,
    pub(super) write_audit: WriteAuditService,
    pub(super) write_control: Arc<WriteControl>,
    /// `Some` なら収集中かの関門も通す(製品の構成と同じ)。
    pub(super) controller: Option<CollectionController>,
    pub(super) key: ApiKeyContext,
    pub(super) conn_id: i64,
    /// `line.guard` のグループ(条件のタグ `line.guard.state` だけ)。
    pub(super) guard_group_id: i64,
    _dir: tempfile::TempDir,
}

pub(super) const HIGH: &str = "line.g.high";
pub(super) const LOW: &str = "line.g.low";
pub(super) const GO: &str = "line.g.go";
pub(super) const STATE: &str = "line.guard.state";

pub(super) fn num(tag: &str, value: f64) -> (String, Option<RequestedValue>) {
    (tag.to_string(), Some(RequestedValue::Num(value)))
}

pub(super) fn bit(tag: &str, value: bool) -> (String, Option<RequestedValue>) {
    (tag.to_string(), Some(RequestedValue::Bool(value)))
}

/// 番地が逆順の 2 点と、その 2 点目のワードの中の合図の bit。
fn handshake() -> Vec<(String, Option<RequestedValue>)> {
    vec![num(HIGH, 1.0), num(LOW, 2.0), bit(GO, true)]
}

/// 番地の綴り(偽のドライバの解析の結果と同じ)。
pub(super) fn canonical(address: &str) -> String {
    banto_plc::Address::parse(address).unwrap().to_string()
}

fn writes(addresses: &[&str]) -> Vec<String> {
    addresses
        .iter()
        .map(|a| format!("W:{}", canonical(a)))
        .collect()
}

impl Env {
    async fn try_run(
        &self,
        writes: Vec<(String, Option<RequestedValue>)>,
        only_if: Option<(String, Option<RequestedValue>)>,
    ) -> Result<SequenceReport, SequenceInvalid> {
        let deps = WriteDeps {
            manager: &self.manager,
            collection_controller: self.controller.as_ref(),
            write_audit: &self.write_audit,
            write_control: &self.write_control,
        };
        let meta = WriteMeta::parse(Some("job-1".into()), Some("山田".into())).unwrap();
        let request = SequenceRequest::new(writes, only_if)?;
        execute_write_sequence(&deps, &self.key, ExternalChannel::Rest, request, &meta).await
    }

    async fn run(
        &self,
        writes: Vec<(String, Option<RequestedValue>)>,
        only_if: Option<(String, Option<RequestedValue>)>,
    ) -> SequenceReport {
        self.try_run(writes, only_if).await.expect("valid request")
    }

    pub(super) fn calls(&self) -> Vec<String> {
        self.device.lock().unwrap().calls.clone()
    }

    pub(super) fn set(&self, address: &str, value: Value) {
        self.device
            .lock()
            .unwrap()
            .values
            .insert(canonical(address), value);
    }

    pub(super) fn refuse(&self, address: &str, error: ItemError) {
        self.device
            .lock()
            .unwrap()
            .errors
            .insert(canonical(address), error);
    }

    pub(super) async fn rows(&self) -> Vec<Row> {
        self.write_audit.write_pending().await.unwrap();
        sqlx::query_as(
            "SELECT external_name_snapshot, result, detail, correlation_id, operator_claim \
             FROM hub_write_audit ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    pub(super) async fn sql(&self, statement: &str) {
        sqlx::query(sqlx::AssertSqlSafe(statement.to_string()))
            .execute(&self.pool)
            .await
            .unwrap();
    }

    pub(super) async fn commit(&self) {
        self.manager
            .commit_catalog(
                &banto_collect::RegistrySnapshot::load(&self.pool)
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
    }

    async fn hide_guard(&self) {
        self.manager
            .replace_group_publication(
                self.guard_group_id,
                serde_json::from_value(serde_json::json!({
                    "rest": false, "grpc": true, "mcp": true, "mqtt": true, "opcua": true,
                }))
                .unwrap(),
                None,
                &crate::audit::AuditActor::account("testadmin", 1, None, "admin"),
            )
            .await
            .unwrap();
    }
}

fn states(report: &SequenceReport) -> Vec<SequenceState> {
    report.writes.iter().map(|w| w.state).collect()
}

pub(super) async fn env() -> Env {
    env_with(FakePlcDriver::new("modbus-tcp")).await
}

pub(super) async fn env_with(inner: FakePlcDriver) -> Env {
    let device = Arc::new(Mutex::new(Device::default()));
    let mut registry = DriverRegistry::new();
    registry
        .register(DriverEntry::session(Arc::new(RecordingDriver {
            inner,
            device: Arc::clone(&device),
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

    let connection = |name: &str, protocol: &str| PlcConnectionInput {
        name: name.to_string(),
        protocol: protocol.to_string(),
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
    };
    let connections = manager.plc_connections();
    let line = connections
        .create(connection("line", "modbus-tcp"))
        .await
        .unwrap();
    let other = connections
        .create(connection("other", "modbus-tcp"))
        .await
        .unwrap();
    let mem = connections
        .create(connection(
            banto_tags::MEM_CONNECTION_NAME,
            banto_tags::VIRTUAL_PROTOCOL,
        ))
        .await
        .unwrap();
    let groups = CollectionGroupService::new(pool.clone());
    let mut group_ids = HashMap::new();
    for (name, conn_id) in [
        ("g", line.id),
        ("guard", line.id),
        ("g2", other.id),
        ("m", mem.id),
    ] {
        let group = groups
            .create(CollectionGroupInput {
                name: name.into(),
                plc_connection_id: conn_id,
                period_ms: 1_000,
                enabled: true,
                writable: true,
                query_sql: None,
            })
            .await
            .unwrap();
        group_ids.insert(name, group.id);
    }
    let tag = |group: &str, name: &str, address: &str, data_type: &str| TagInput {
        comment: None,
        name: name.into(),
        collection_group_id: group_ids[group],
        address: address.into(),
        data_type: data_type.into(),
        string_length: None,
        string_encoding: "utf8".into(),
        raw_lo: None,
        raw_hi: None,
        eng_lo: None,
        eng_hi: None,
        unit: None,
        decimals: 0,
        enabled: true,
        writable: Some(true),
        write_kind: None,
        tag_kind: "plc".into(),
        expression: None,
        retain: false,
        expected_revision: None,
    };
    let tags = TagService::new(pool.clone());
    for input in [
        tag("g", "high", "40011", "u16"),
        tag("g", "low", "40010", "u16"),
        tag("g", "go", "40010.3", "bit"),
        tag("g", "real", "40050", "f32"),
        TagInput {
            raw_lo: Some(0.0),
            raw_hi: Some(1000.0),
            eng_lo: Some(0.0),
            eng_hi: Some(100.0),
            ..tag("g", "scaled", "40060", "u16")
        },
        TagInput {
            enabled: false,
            ..tag("g", "off", "40070", "u16")
        },
        // 条件のタグは書込み可でなくてよい。
        TagInput {
            writable: Some(false),
            ..tag("guard", "state", "40080", "i16")
        },
        tag("g2", "far", "40001", "u16"),
        TagInput {
            tag_kind: "internal".into(),
            ..tag("m", "memo", "", "u16")
        },
    ] {
        tags.create(input).await.unwrap();
    }

    let issued = ApiKeysService::new(pool.clone())
        .issue("scada", vec![], None)
        .await
        .unwrap();
    let env = Env {
        write_audit: WriteAuditService::new(pool.clone()),
        write_control: Arc::new(WriteControl::new(true)),
        controller: None,
        key: ApiKeyContext {
            id: issued.id,
            name: issued.name,
            prefix: issued.prefix,
            scopes: issued.scopes,
            mode: Some(banto_api_keys::ApiKeyMode::Published),
            last_used_at_ms: None,
        },
        conn_id: line.id,
        guard_group_id: group_ids["guard"],
        pool,
        manager,
        device,
        _dir: dir,
    };
    env.commit().await;
    let handle = env.manager.sessions().ensure_connection(&line).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while handle.read(Vec::new()).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "never connected");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    env
}

/// 全件の成功: 要求の順に 1 件ずつ。監査は全件 `ok` で、自己申告の 2 つが全部の行に付く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_completed_sequence_writes_in_request_order_and_audits_every_item() {
    let env = env().await;
    let report = env.run(handshake(), None).await;
    assert_eq!(report.outcome, SequenceResult::Completed, "{report:?}");
    assert_eq!(states(&report), vec![SequenceState::Ok; 3]);
    assert_eq!((report.error, &report.detail), (None, &None));
    assert_eq!(env.calls(), writes(&["40011", "40010", "40010.3"]));
    let rows = env.rows().await;
    assert_eq!(
        rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        [HIGH, LOW, GO]
    );
    for (_, result, detail, correlation, operator) in &rows {
        assert_eq!(result, "ok");
        assert_eq!(detail.as_deref(), Some(r#"{"target":"plc"}"#));
        assert_eq!(correlation.as_deref(), Some("job-1"));
        assert_eq!(operator.as_deref(), Some("山田"));
    }
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM hub_write_audit ORDER BY id")
        .fetch_all(&env.pool)
        .await
        .unwrap();
    assert_eq!(
        report.writes.iter().map(|w| w.audit_id).collect::<Vec<_>>(),
        ids.into_iter().map(Some).collect::<Vec<_>>()
    );
}

/// 確かな失敗と結果不明のどちらでも、合図の bit は送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_or_uncertain_item_leaves_the_trigger_unsent() {
    for (error, state, audit, code) in [
        (
            ItemError::Device(DeviceError::new(2, "偽: 断りました")),
            SequenceState::Failed,
            "failed",
            "write_failed",
        ),
        (
            ItemError::Indeterminate("偽: 応答なし".into()),
            SequenceState::Uncertain,
            "uncertain",
            "write_uncertain",
        ),
    ] {
        let env = env().await;
        env.refuse("40010", error);
        let report = env.run(handshake(), None).await;
        assert_eq!(report.outcome, SequenceResult::Stopped, "{report:?}");
        assert_eq!(
            states(&report),
            [SequenceState::Ok, state, SequenceState::NotSent]
        );
        assert_eq!(report.error, None);
        assert_eq!(report.writes[1].error, Some(code));
        assert_eq!(report.writes[2].error, None);
        assert!(report.writes.iter().all(|w| w.audit_id.is_some()));
        assert_eq!(env.calls(), writes(&["40011", "40010"]));
        let rows = env.rows().await;
        let results: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
        assert_eq!(results, ["ok", audit, "failed"]);
        assert!(rows[2].2.as_deref().unwrap().contains("送っていません"));
        assert!(rows.iter().all(|r| r.3.as_deref() == Some("job-1")));
    }
}

/// 事前の検査で 1 件でも通らなければ、どの件も送らず、書込みの監査の行も作らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_refused_item_refuses_the_whole_sequence() {
    for (bad, code, audited) in [
        (num("line.g.absent", 1.0), "not_found", true),
        (num(STATE, 1.0), "not_writable", true),
        (num("line.g.off", 1.0), "tag_disabled", true),
        (bit(LOW, true), "unsupported_value_type", false),
        (num(LOW, 70000.0), "value_out_of_range", false),
        ((LOW.to_string(), None), "unsupported_value_type", false),
    ] {
        let env = env().await;
        let report = env
            .run(vec![num(HIGH, 1.0), bad.clone(), bit(GO, true)], None)
            .await;
        assert_eq!(report.outcome, SequenceResult::Rejected, "{report:?}");
        assert_eq!(states(&report), vec![SequenceState::NotSent; 3]);
        let errors: Vec<_> = report.writes.iter().map(|w| w.error.unwrap()).collect();
        assert_eq!(errors, ["batch_aborted", code, "batch_aborted"]);
        assert!(report.writes.iter().all(|w| w.audit_id.is_none()));
        assert!(env.calls().is_empty());
        let rows = env.rows().await;
        assert_eq!(rows.len(), usize::from(audited), "{rows:?}");
        for row in &rows {
            assert_eq!(
                (row.0.as_str(), row.1.as_str()),
                (bad.0.as_str(), "rejected")
            );
            assert_eq!(row.3.as_deref(), Some("job-1"));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_connections_and_internal_tags_are_refused() {
    let env = env().await;
    for (writes, only_if, code) in [
        (
            vec![num(HIGH, 1.0), num("other.g2.far", 1.0)],
            None,
            "connection_mismatch",
        ),
        (
            vec![num(HIGH, 1.0), num("mem.m.memo", 1.0)],
            None,
            "not_plc_backed",
        ),
        (
            handshake(),
            Some(num("other.g2.far", 0.0)),
            "connection_mismatch",
        ),
        (handshake(), Some(num("mem.m.memo", 0.0)), "not_plc_backed"),
    ] {
        let report = env.run(writes, only_if).await;
        assert_eq!(report.outcome, SequenceResult::Rejected);
        assert_eq!(report.error, Some(code), "{report:?}");
        assert!(states(&report).iter().all(|s| *s == SequenceState::NotSent));
    }
    assert!(env.calls().is_empty());
    assert!(env.rows().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_off_audits_every_item_and_sends_nothing() {
    let env = env().await;
    env.write_control.disable();
    let report = env.run(handshake(), Some(num(STATE, 0.0))).await;
    assert_eq!(report.outcome, SequenceResult::Rejected);
    assert_eq!(report.error, Some("writes_disabled"));
    assert!(env.calls().is_empty(), "not even the condition is read");
    let rows = env.rows().await;
    assert_eq!(rows.len(), 3);
    assert!(rows
        .iter()
        .all(|r| r.1 == "suppressed_disabled" && r.4.as_deref() == Some("山田")));
}

/// 監査の行が 1 件でも作れなければ何も送らず、作れた行は `failed` で確定する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_audit_row_stops_everything_before_sending() {
    let env = env().await;
    env.sql(&format!(
        "CREATE TRIGGER no_audit BEFORE INSERT ON hub_write_audit \
         WHEN NEW.external_name_snapshot = '{GO}' BEGIN SELECT RAISE(ABORT, 'full'); END"
    ))
    .await;
    let report = env.run(handshake(), None).await;
    assert_eq!(report.outcome, SequenceResult::Rejected);
    assert_eq!(report.error, Some("audit_write_failed"));
    assert_eq!(states(&report), vec![SequenceState::NotSent; 3]);
    assert!(env.calls().is_empty());
    let rows = env.rows().await;
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|r| r.1 == "failed" && r.2.as_deref().unwrap().contains("送っていません")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_session_nothing_is_dialed_or_sent() {
    let env = env().await;
    env.manager.sessions().stop_and_join(env.conn_id).await;
    let report = env.run(handshake(), None).await;
    assert_eq!(report.outcome, SequenceResult::Rejected);
    assert_eq!(report.error, Some("write_failed"));
    assert!(env.calls().is_empty());
    let rows = env.rows().await;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| r.1 == "failed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_if_decides_from_the_device_value() {
    let env = env().await;
    env.set("40080", Value::F64(-5.0));
    let read = format!("R:{}", canonical("40080"));

    let report = env.run(handshake(), Some(num(STATE, -5.0))).await;
    assert_eq!(report.outcome, SequenceResult::Completed, "{report:?}");
    let mut expected = vec![read.clone()];
    expected.extend(writes(&["40011", "40010", "40010.3"]));
    assert_eq!(env.calls(), expected);

    env.device.lock().unwrap().calls.clear();
    let report = env.run(handshake(), Some(num(STATE, 1.0))).await;
    assert_eq!(report.outcome, SequenceResult::ConditionNotMet);
    assert_eq!(report.error, Some("condition_not_met"));
    assert_eq!(report.current, Some(Value::F64(-5.0)));
    assert_eq!(states(&report), vec![SequenceState::NotSent; 3]);
    assert!(report.writes.iter().all(|w| w.audit_id.is_some()));
    assert_eq!(env.calls(), std::slice::from_ref(&read));

    env.refuse("40080", ItemError::Device(DeviceError::new(2, "偽")));
    let report = env.run(handshake(), Some(num(STATE, -5.0))).await;
    assert_eq!(report.outcome, SequenceResult::ConditionUnreadable);
    assert_eq!(report.error, Some("condition_unreadable"));
    assert_eq!(report.current, None);
    assert_eq!(env.calls(), [read.clone(), read]);

    let rows = env.rows().await;
    assert_eq!(rows.len(), 9);
    assert!(rows[3..]
        .iter()
        .all(|r| r.1 == "failed" && r.2.as_deref().unwrap().contains("送っていません")));

    // 書く先と同じ bit のタグも条件にできる(上の成功で true になっている)。
    let report = env.run(vec![bit(GO, false)], Some(bit(GO, true))).await;
    assert_eq!(report.outcome, SequenceResult::Completed, "{report:?}");
    let report = env.run(vec![bit(GO, true)], Some(bit(GO, true))).await;
    assert_eq!(report.current, Some(Value::Bit(false)), "{report:?}");
}

/// 条件のタグの型・値の誤りは要求の形の誤り(422)。公開・有効は 200 の `rejected`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_if_accepts_only_comparable_published_enabled_tags() {
    let env = env().await;
    for (condition, code) in [
        (num("line.g.real", 0.0), "unsupported_condition_type"),
        (num("line.g.scaled", 0.0), "unsupported_condition_type"),
        (bit(STATE, true), "unsupported_value_type"),
        (num(GO, 1.0), "unsupported_value_type"),
        (num(STATE, 1.5), "value_out_of_range"),
        (num(STATE, 40000.0), "value_out_of_range"),
        ((STATE.to_string(), None), "unsupported_value_type"),
    ] {
        let invalid = env
            .try_run(handshake(), Some(condition.clone()))
            .await
            .unwrap_err();
        assert_eq!(invalid.error, code, "{condition:?}");
    }
    for (condition, code) in [
        (num("line.g.absent", 0.0), "not_found"),
        (num("line.g.off", 0.0), "tag_disabled"),
    ] {
        let report = env.run(handshake(), Some(condition)).await;
        assert_eq!(report.outcome, SequenceResult::Rejected);
        assert_eq!(report.error, Some(code));
    }
    env.hide_guard().await;
    let report = env.run(handshake(), Some(num(STATE, 0.0))).await;
    assert_eq!(report.error, Some("not_found"));
    assert!(env.calls().is_empty());
    assert!(env.rows().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_collection_refuses_before_the_tag_checks() {
    let mut env = env().await;
    env.controller = Some(CollectionController::new(env.manager.clone()));
    let report = env.run(vec![num("line.g.absent", 1.0)], None).await;
    assert_eq!(report.outcome, SequenceResult::Rejected);
    assert_eq!(report.error, Some("collection_not_running"));
    assert_eq!(states(&report), [SequenceState::NotSent]);
    assert!(env.calls().is_empty());
    assert!(env.rows().await.is_empty());
}

#[test]
fn the_request_shape_is_checked_first() {
    let error = |writes| SequenceRequest::new(writes, None).unwrap_err().error;
    assert_eq!(error(vec![]), "invalid_sequence");
    let many = |n: usize| (0..n).map(|i| num(&format!("t{i}"), 0.0)).collect();
    assert_eq!(error(many(17)), "invalid_sequence");
    assert!(SequenceRequest::new(many(16), None).is_ok());
    assert_eq!(
        error(vec![num(HIGH, 1.0), num(LOW, 1.0), num(HIGH, 2.0)]),
        "duplicate_tag_in_batch"
    );
}

/// 監査の行を作った後・送る前に設定や公開が変わったら、条件も読まずに何も書かない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_after_the_checks_sends_nothing() {
    for hide in [false, true] {
        let env = env().await;
        let (reached, resume) =
            super::test_hooks::pause_after_verify(&format!("api:{:p}", env.manager.as_ref()));
        let change = async {
            tokio::time::timeout(Duration::from_secs(10), reached)
                .await
                .unwrap()
                .unwrap();
            if hide {
                env.hide_guard().await;
            } else {
                env.sql("UPDATE tags SET address = '40012' WHERE name = 'high'")
                    .await;
                env.commit().await;
            }
            resume.send(()).unwrap();
        };
        let (report, ()) = tokio::join!(env.run(handshake(), Some(num(STATE, 1.0))), change);
        assert_eq!(report.outcome, SequenceResult::Rejected, "{report:?}");
        assert_eq!(report.error, Some("write_target_changed"));
        assert_eq!(report.current, None);
        assert!(env.calls().is_empty());
        let rows = env.rows().await;
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.1 == "failed"));
    }
}

/// 条件を読んでいる間に、そのタグの公開が止まったら、読んだ値を返さない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_condition_value_is_withheld_once_the_tag_is_hidden() {
    let env = env().await;
    env.set("40080", Value::F64(7.0));
    let (reached_tx, reached) = oneshot::channel();
    let (resume, resume_rx) = oneshot::channel();
    env.device.lock().unwrap().hold_read = Some((reached_tx, resume_rx));
    let hide = async {
        tokio::time::timeout(Duration::from_secs(10), reached)
            .await
            .unwrap()
            .unwrap();
        env.hide_guard().await;
        resume.send(()).unwrap();
    };
    let (report, ()) = tokio::join!(env.run(handshake(), Some(num(STATE, 1.0))), hide);
    assert_eq!(report.outcome, SequenceResult::ConditionNotMet);
    assert_eq!(report.current, None);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Interruption {
    Stop,
    /// 停止してすぐ再開する。受付は有効に戻るが、前の控えは戻らない。
    StopAndResume,
    Shutdown,
}

/// 受理の後に受付停止か Hub の終了が始まったら、どの段階でも、まだ送っていない件は送らない。
/// 送った件の結果はそのまま確定する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interruption_after_admission_keeps_the_unsent_items_off_the_wire() {
    use Interruption::{Shutdown, Stop, StopAndResume};
    for interruption in [Stop, StopAndResume, Shutdown] {
        // (止める所, 送った件数, 条件を読んだか)
        for (at, sent, guard_read) in [
            ("first audit row", 0, false),
            ("before the job", 0, false),
            ("guard read", 0, true),
            ("first write", 1, true),
        ] {
            let case = format!("{interruption:?} at {at}");
            let env = env().await;
            let (control, detached) = (env.write_control.clone(), env.manager.detached().clone());
            let interrupt = move || match interruption {
                Stop => control.disable(),
                StopAndResume => {
                    control.disable();
                    control.enable();
                }
                Shutdown => detached.close(),
            };
            let run = env.run(handshake(), Some(num(STATE, 0.0)));
            let manager = env.manager.as_ref();
            let hook = match at {
                "first audit row" => Some(format!("sequence-row:{manager:p}")),
                "before the job" => Some(format!("api:{manager:p}")),
                _ => None,
            };
            let report = if let Some(hook) = hook {
                let (reached, resume) = super::test_hooks::pause_after_verify(&hook);
                let step = async {
                    tokio::time::timeout(Duration::from_secs(10), reached)
                        .await
                        .unwrap()
                        .unwrap();
                    interrupt();
                    resume.send(()).unwrap();
                };
                tokio::join!(run, step).0
            } else {
                let address = if at == "guard read" { "40080" } else { "40011" };
                env.device
                    .lock()
                    .unwrap()
                    .on_call
                    .insert(canonical(address), Box::new(interrupt));
                run.await
            };

            let (outcome, code) = (
                if sent == 0 {
                    SequenceResult::Rejected
                } else {
                    SequenceResult::Stopped
                },
                if interruption == Shutdown {
                    "shutting_down"
                } else {
                    "writes_disabled"
                },
            );
            assert_eq!(report.outcome, outcome, "{case}: {report:?}");
            assert_eq!(report.error, Some(code), "{case}");
            assert!(report.detail.is_some(), "{case}");
            let mut expected = vec![SequenceState::Ok; sent];
            expected.resize(3, SequenceState::NotSent);
            assert_eq!(states(&report), expected, "{case}");
            let mut calls = Vec::new();
            if guard_read {
                calls.push(format!("R:{}", canonical("40080")));
            }
            calls.extend(writes(&["40011"][..sent]));
            assert_eq!(env.calls(), calls, "{case}");
            let rows = env.rows().await;
            assert_eq!(rows.len(), 3, "{case}");
            for (index, row) in rows.iter().enumerate() {
                if index < sent {
                    assert_eq!(row.1, "ok", "{case}");
                } else {
                    assert_eq!(row.1, "failed", "{case}");
                    let detail = row.2.as_deref().unwrap();
                    assert!(detail.contains("送っていません: "), "{case}: {detail}");
                }
            }
            if interruption == StopAndResume {
                let report = env.run(handshake(), None).await;
                assert_eq!(report.outcome, SequenceResult::Completed, "{case}");
            }
        }
    }
}
