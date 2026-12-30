//! #1280(docs/hub/hub-manual-write-design.md §4.3・§9 の PR1 の試験): 管理 UI の書き込みの
//! 照合の境界。実機ではなく、届いた先(`unit_id`・番地・生の値)を記録する偽の Modbus の
//! セッションで確かめる。照合と送信の間の変更は、試験だけの差し込み口
//! (`super::test_hooks`、`correlation_id` ごと)で挟む。
//!
//! 境界 6(broker が比べてから渡すまでにセッションを入れ替えられないこと)は broker の単体
//! 試験(`banto_broker` の `a_confirmed_write_reaches_only_the_session_started_for_that_target`)。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use banto_driver_api::{
    BoxFuture, ConnectContext, DriverBase, DriverEntry, DriverRegistry, FatalError, ItemError,
    KindName, Session, SessionDriver, Settings, TagSpec, Value, WriteItem,
};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, TagInput, TagService,
};

use super::test_hooks::pause_after_verify;
use super::{
    admin_write_target, execute_write, RequestedValue, WriteDeps, WriteMeta, WritePrincipal,
    WriteRejection,
};
use crate::audit::AuditActor;
use crate::broker_glue::{BrokerSimRegistry, HubDrivers, HubSessions};
use crate::hub::CollectorManager;
use crate::test_support::FakePlcDriver;
use crate::write_audit::WriteAuditService;
use crate::write_control::WriteControl;

/// 偽のセッションが受け取った 1 件(どの `unit_id` のセッションに、どの番地へ、どの値)。
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    unit_id: String,
    address: String,
    value: Value,
}

/// この生の値を書くと、結果の分からない(`Indeterminate`)書き込みになる。
const UNCERTAIN_RAW: f64 = 770.0;

/// `modbus-tcp` の偽のドライバ。アドレスの読み方などは `FakePlcDriver` に任せ、セッションは
/// つないだときの `unit_id` を持って、書き込みを記録する。
struct RecordingDriver {
    inner: FakePlcDriver,
    seen: Arc<Mutex<Vec<Seen>>>,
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
        let mut kinds = self.inner.supported_kinds();
        kinds.push(KindName::String);
        kinds
    }
}

impl SessionDriver for RecordingDriver {
    fn connect(
        &self,
        settings: &Settings,
        _cx: ConnectContext,
    ) -> BoxFuture<'static, Result<Box<dyn Session>, FatalError>> {
        let unit_id = settings.get("unit_id").unwrap_or_default().to_string();
        let seen = Arc::clone(&self.seen);
        Box::pin(
            async move { Ok(Box::new(RecordingSession { unit_id, seen }) as Box<dyn Session>) },
        )
    }
}

struct RecordingSession {
    unit_id: String,
    seen: Arc<Mutex<Vec<Seen>>>,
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
            Ok(items
                .iter()
                .map(|item| {
                    self.seen.lock().unwrap().push(Seen {
                        unit_id: self.unit_id.clone(),
                        address: item.spec.address.canonical.clone(),
                        value: item.value.clone(),
                    });
                    if item.value == Value::F64(UNCERTAIN_RAW) {
                        Err(ItemError::Indeterminate("偽: 応答が来ませんでした".into()))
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
    seen: Arc<Mutex<Vec<Seen>>>,
    write_audit: WriteAuditService,
    write_control: WriteControl,
    conn_id: i64,
    /// 数値のタグ(`40001`、生 0〜1000 ↔ 工学値 0〜100)。
    tag_id: i64,
    /// 文字列のタグ(`40010`、4 語、utf8)。
    string_tag_id: i64,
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

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    async fn sql(&self, statement: &str) {
        sqlx::query(sqlx::AssertSqlSafe(statement.to_string()))
            .execute(&self.pool)
            .await
            .unwrap();
    }

    /// DB の今の行で catalog を入れ替える(画面で保存して反映したのと同じ)。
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

    /// DB の今の接続の行でセッションを始め、つながるまで待つ。
    async fn start_session(&self) {
        let conn = self
            .manager
            .plc_connections()
            .get(self.conn_id)
            .await
            .unwrap();
        let handle = self.manager.sessions().ensure_connection(&conn).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while handle.read(Vec::new()).await.is_err() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "session never connected"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn target(&self, tag_id: i64) -> String {
        admin_write_target(&self.deps(), tag_id)
            .await
            .unwrap()
            .target
    }

    async fn name(&self, tag_id: i64) -> String {
        super::catalog_entry_by_id(&self.manager, tag_id)
            .unwrap()
            .external_name
    }

    async fn last_row(&self) -> (String, String, Option<String>) {
        sqlx::query_as(
            "SELECT action, result, detail FROM hub_write_audit ORDER BY id DESC LIMIT 1",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

fn editor() -> AuditActor {
    AuditActor {
        username: "editor1".to_string(),
        id: Some(2),
        uid: None,
        role: "editor".to_string(),
        kind: "account".to_string(),
    }
}

fn meta(correlation_id: &str) -> WriteMeta {
    WriteMeta::parse(Some(correlation_id.to_string()), None).unwrap()
}

/// 番地 `text` の、偽のドライバでの正規の書き方。
fn canonical(text: &str) -> String {
    banto_plc::Address::parse(text).unwrap().to_string()
}

async fn env() -> Env {
    env_with(FakePlcDriver::new("modbus-tcp")).await
}

/// `inner` の能力を名乗る記録用のドライバで環境を作る。
async fn env_with(inner: FakePlcDriver) -> Env {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = DriverRegistry::new();
    registry
        .register(DriverEntry::session(Arc::new(RecordingDriver {
            inner,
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
            writable: true,
            query_sql: None,
        })
        .await
        .unwrap();
    let tag = |name: &str, address: &str, data_type: &str| TagInput {
        comment: None,
        name: name.into(),
        collection_group_id: group.id,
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
    let numeric = tags
        .create(TagInput {
            raw_lo: Some(0.0),
            raw_hi: Some(1000.0),
            eng_lo: Some(0.0),
            eng_hi: Some(100.0),
            ..tag("level", "40001", "u16")
        })
        .await
        .unwrap();
    let string = tags
        .create(TagInput {
            string_length: Some(4),
            ..tag("label", "40010", "string")
        })
        .await
        .unwrap();
    let env = Env {
        pool: pool.clone(),
        manager,
        seen,
        write_audit: WriteAuditService::new(pool.clone()),
        write_control: WriteControl::new(true),
        conn_id: conn.id,
        tag_id: numeric.id,
        string_tag_id: string.id,
        _dir: dir,
    };
    env.commit().await;
    env.start_session().await;
    env
}

/// 管理 UI の書き込み(`expected_target` で照合する)。
async fn admin_write(
    env: &Env,
    tag_id: i64,
    expected_target: &str,
    value: RequestedValue,
    correlation_id: &str,
) -> super::WriteOutcome {
    let actor = editor();
    execute_write(
        &env.deps(),
        WritePrincipal::AdminUi {
            actor: &actor,
            expected_target,
        },
        &env.name(tag_id).await,
        Some(value),
        &meta(correlation_id),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confirmed_write_sends_the_confirmed_raw_value_to_the_confirmed_address() {
    let env = env().await;
    let target = env.target(env.tag_id).await;
    let outcome = admin_write(&env, env.tag_id, &target, RequestedValue::Num(50.0), "ok-1").await;
    let ok = outcome.result.expect("write");
    assert_eq!(ok.target, Some("plc"));
    assert_eq!(
        env.seen(),
        vec![Seen {
            unit_id: "1".into(),
            address: canonical("40001"),
            value: Value::F64(500.0),
        }]
    );
    assert_eq!(env.last_row().await.1, "ok");
}

/// 境界 1: 識別子を読んだ後・要求の前に、タグだけを変える → 409、どこにも送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boundary_1_a_tag_change_before_the_request_is_refused() {
    let env = env().await;
    let other_group = CollectionGroupService::new(env.pool.clone())
        .create(CollectionGroupInput {
            name: "g2".into(),
            plc_connection_id: env.conn_id,
            period_ms: 1_000,
            enabled: true,
            writable: true,
            query_sql: None,
        })
        .await
        .unwrap();
    let changes = [
        ("番地", "UPDATE tags SET address = '40002'".to_string()),
        ("スケーリング", "UPDATE tags SET eng_hi = 200".to_string()),
        (
            "送り先の割り付け(グループ)",
            format!("UPDATE tags SET collection_group_id = {}", other_group.id),
        ),
    ];
    for (i, (label, change)) in changes.iter().enumerate() {
        let target = env.target(env.tag_id).await;
        env.sql(&format!("{change} WHERE id = {}", env.tag_id))
            .await;
        env.commit().await;
        let outcome = admin_write(
            &env,
            env.tag_id,
            &target,
            RequestedValue::Num(50.0),
            &format!("b1-{i}"),
        )
        .await;
        assert!(
            matches!(outcome.result, Err(WriteRejection::WriteTargetChanged(_))),
            "{label}: {:?}",
            outcome.result
        );
        assert_eq!(outcome.audit_id, None, "{label}");
        assert_eq!(
            env.last_row().await,
            (
                "write".into(),
                "rejected".into(),
                Some("write_target_changed".into())
            ),
            "{label}"
        );
    }
    assert_eq!(env.seen(), vec![], "nothing reached any device");
}

/// 境界 1b: 文字列タグの `string_length`・`string_encoding` だけを変える → 409、送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boundary_1b_a_string_length_or_encoding_change_is_refused() {
    let env = env().await;
    for (i, change) in [
        "UPDATE tags SET string_length = 8",
        "UPDATE tags SET string_encoding = 'shift_jis'",
    ]
    .iter()
    .enumerate()
    {
        let target = env.target(env.string_tag_id).await;
        env.sql(&format!("{change} WHERE id = {}", env.string_tag_id))
            .await;
        let outcome = admin_write(
            &env,
            env.string_tag_id,
            &target,
            RequestedValue::Str("AB".into()),
            &format!("b1b-{i}"),
        )
        .await;
        assert!(
            matches!(outcome.result, Err(WriteRejection::WriteTargetChanged(_))),
            "{change}: {:?}",
            outcome.result
        );
    }
    assert_eq!(env.seen(), vec![]);
}

/// 境界 2: 接続の設定だけ(Modbus の `unit_id`。接続の ID・ホスト・ポートは同じ)を変える
/// → 409、送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boundary_2_a_unit_id_change_before_the_request_is_refused() {
    let env = env().await;
    let target = env.target(env.tag_id).await;
    env.sql(&format!(
        "UPDATE plc_connections SET settings = json_set(settings, '$.unit_id', 2) WHERE id = {}",
        env.conn_id
    ))
    .await;
    let outcome = admin_write(&env, env.tag_id, &target, RequestedValue::Num(50.0), "b2").await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::WriteTargetChanged(_))),
        "{:?}",
        outcome.result
    );
    assert_eq!(env.seen(), vec![]);
}

/// 境界 3: 照合の後・送る前にタグだけを変える(接続・セッションは同じ)→ 照合した一組の
/// 番地・スケーリングで送る(新しい設定では送らない)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boundary_3_a_tag_change_after_the_check_is_not_picked_up() {
    let env = env().await;
    let target = env.target(env.tag_id).await;
    let (reached, resume) = pause_after_verify("b3");
    let write = admin_write(&env, env.tag_id, &target, RequestedValue::Num(50.0), "b3");
    let change = async {
        reached.await.unwrap();
        env.sql(&format!(
            "UPDATE tags SET address = '40002', eng_hi = 200 WHERE id = {}",
            env.tag_id
        ))
        .await;
        env.commit().await;
        resume.send(()).unwrap();
    };
    let (outcome, ()) = tokio::join!(write, change);
    outcome.result.expect("write");
    assert_eq!(
        env.seen(),
        vec![Seen {
            unit_id: "1".into(),
            address: canonical("40001"),
            value: Value::F64(500.0),
        }],
        "the confirmed address and scaling, not the new ones (40002, 250)"
    );
}

/// 境界 4: 照合の後・送る前に接続の設定(`unit_id`)を変え、セッションを作り直す → broker の
/// 指紋の比べで送らない。監査の行は `failed`、409。新しい `unit_id` にも古いのにも届かない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boundary_4_a_session_re_created_for_new_settings_gets_nothing() {
    let env = env().await;
    let target = env.target(env.tag_id).await;
    let (reached, resume) = pause_after_verify("b4");
    let write = admin_write(&env, env.tag_id, &target, RequestedValue::Num(50.0), "b4");
    let change = async {
        reached.await.unwrap();
        env.sql(&format!(
            "UPDATE plc_connections SET settings = json_set(settings, '$.unit_id', 2) WHERE id = {}",
            env.conn_id
        ))
        .await;
        env.manager.sessions().stop_and_join(env.conn_id).await;
        env.start_session().await;
        resume.send(()).unwrap();
    };
    let (outcome, ()) = tokio::join!(write, change);
    assert!(
        matches!(outcome.result, Err(WriteRejection::WriteTargetChanged(_))),
        "{:?}",
        outcome.result
    );
    assert!(
        outcome.audit_id.is_some(),
        "the row was made before sending"
    );
    let (action, result, _) = env.last_row().await;
    assert_eq!((action.as_str(), result.as_str()), ("write", "failed"));
    assert_eq!(env.seen(), vec![], "neither unit_id 1 nor 2 got the write");
}

/// 境界 5: 照合の後・送る前に接続の設定(`unit_id`)を変えるが、セッションは古いまま
/// → 確認した(古い)`unit_id` に届く。新しい `unit_id` には届かない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boundary_5_the_old_session_still_reaches_the_confirmed_unit() {
    let env = env().await;
    let target = env.target(env.tag_id).await;
    let (reached, resume) = pause_after_verify("b5");
    let write = admin_write(&env, env.tag_id, &target, RequestedValue::Num(50.0), "b5");
    let change = async {
        reached.await.unwrap();
        env.sql(&format!(
            "UPDATE plc_connections SET settings = json_set(settings, '$.unit_id', 2) WHERE id = {}",
            env.conn_id
        ))
        .await;
        resume.send(()).unwrap();
    };
    let (outcome, ()) = tokio::join!(write, change);
    outcome.result.expect("write");
    let seen = env.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].unit_id, "1");
}

/// 表示だけの欄(接続の名前、タグの説明・単位・表示の桁・行の版)を変えても識別子は
/// 変わらず、確認した書き込みはそのまま通る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn display_only_changes_keep_the_identifier() {
    let env = env().await;
    let target = env.target(env.tag_id).await;
    env.sql(&format!(
        "UPDATE plc_connections SET name = 'line-renamed' WHERE id = {}",
        env.conn_id
    ))
    .await;
    env.sql(&format!(
        "UPDATE tags SET comment = '説明', unit = 'mm', decimals = 2, revision = revision + 1 \
         WHERE id = {}",
        env.tag_id
    ))
    .await;
    env.commit().await;
    assert_eq!(env.target(env.tag_id).await, target);
    let outcome = admin_write(&env, env.tag_id, &target, RequestedValue::Num(10.0), "disp").await;
    outcome.result.expect("write");
    assert_eq!(env.seen().len(), 1);
    // 除く表に無い欄(ここでは接続の設定の鍵の追加)は識別子を変える。
    env.sql(&format!(
        "UPDATE plc_connections SET settings = json_set(settings, '$.extra', 1) WHERE id = {}",
        env.conn_id
    ))
    .await;
    assert_ne!(env.target(env.tag_id).await, target);
}

/// `uncertain`(送ったが結果が分からない)は送り直さない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_uncertain_write_is_not_resent() {
    let env = env().await;
    let target = env.target(env.tag_id).await;
    // 工学値 77 → 生 770(偽のセッションが Indeterminate を返す値)。
    let outcome = admin_write(&env, env.tag_id, &target, RequestedValue::Num(77.0), "unc").await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::WriteUncertain(_))),
        "{:?}",
        outcome.result
    );
    assert_eq!(env.last_row().await.1, "uncertain");
    assert_eq!(env.seen().len(), 1, "sent exactly once");
}

/// PR #1381 のレビュー P2: DB でタグを書込不可に commit したが、catalog へはまだ反映して
/// いない間 → GET は書けない(`settings_not_applied`、識別子は空)、前に取った識別子の
/// POST は 409・送らない・`rejected` の行。反映した後は catalog の理由(`not_writable`)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_db_change_not_yet_in_the_catalog_refuses_the_check_and_the_write() {
    let env = env().await;
    let target = env.target(env.tag_id).await;
    env.sql(&format!(
        "UPDATE tags SET writable = 0 WHERE id = {}",
        env.tag_id
    ))
    .await;

    let shown = admin_write_target(&env.deps(), env.tag_id).await.unwrap();
    assert!(!shown.writable);
    assert_eq!(shown.reason, Some("settings_not_applied"));
    assert_eq!(shown.target, "");

    let outcome = admin_write(&env, env.tag_id, &target, RequestedValue::Num(50.0), "p2-w").await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::WriteTargetChanged(_))),
        "{:?}",
        outcome.result
    );
    assert_eq!(outcome.audit_id, None);
    assert_eq!(
        env.last_row().await,
        (
            "write".into(),
            "rejected".into(),
            Some("write_target_changed".into())
        )
    );
    // 空の識別子を送り返しても通らない。
    let outcome = admin_write(&env, env.tag_id, "", RequestedValue::Num(50.0), "p2-e").await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::WriteTargetChanged(_))),
        "{:?}",
        outcome.result
    );
    assert_eq!(env.seen(), vec![], "nothing reached any device");

    env.commit().await;
    let shown = admin_write_target(&env.deps(), env.tag_id).await.unwrap();
    assert_eq!(shown.reason, Some("not_writable"));
}

/// PR #1381 のレビュー P3: DB でタグを改名したが catalog へはまだ反映していない間 →
/// GET は書けない(`settings_not_applied`)、前に取った識別子の POST は 409・送らない。
/// 反映した後は書けて、新しい名前の識別子が返る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rename_not_yet_in_the_catalog_refuses_the_check_and_the_write() {
    let env = env().await;
    let target = env.target(env.tag_id).await;
    env.sql(&format!(
        "UPDATE tags SET name = 'renamed_tag' WHERE id = {}",
        env.tag_id
    ))
    .await;

    let shown = admin_write_target(&env.deps(), env.tag_id).await.unwrap();
    assert!(!shown.writable);
    assert_eq!(shown.reason, Some("settings_not_applied"));
    assert_eq!(shown.target, "");

    let outcome = admin_write(&env, env.tag_id, &target, RequestedValue::Num(50.0), "p3-w").await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::WriteTargetChanged(_))),
        "{:?}",
        outcome.result
    );
    assert_eq!(env.seen(), vec![], "nothing reached any device");

    env.commit().await;
    let shown = admin_write_target(&env.deps(), env.tag_id).await.unwrap();
    assert!(shown.writable, "{:?}", shown.reason);
    assert_ne!(shown.target, target, "the identifier includes the name");
    assert_eq!(shown.target, env.target(env.tag_id).await);
}

/// PR #1381 のレビュー P2: DB でタグを別の接続のグループへ移したが、catalog は古いまま
/// → GET は書けない、前に取った識別子の POST は 409、どちらの接続にも送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_move_not_yet_in_the_catalog_reaches_neither_connection() {
    let env = env().await;
    let other_conn = env
        .manager
        .plc_connections()
        .create(PlcConnectionInput {
            name: "line2".to_string(),
            protocol: "modbus-tcp".to_string(),
            host: "127.0.0.1".to_string(),
            port: 502,
            unit_id: 2,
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
    let other_group = CollectionGroupService::new(env.pool.clone())
        .create(CollectionGroupInput {
            name: "g2".into(),
            plc_connection_id: other_conn.id,
            period_ms: 1_000,
            enabled: true,
            writable: true,
            query_sql: None,
        })
        .await
        .unwrap();
    // 新しい接続のセッションも動かしておく(送られたら記録に残る)。
    env.commit().await;
    let handle = env
        .manager
        .sessions()
        .ensure_connection(&other_conn)
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while handle.read(Vec::new()).await.is_err() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "session never connected"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let target = env.target(env.tag_id).await;
    env.sql(&format!(
        "UPDATE tags SET collection_group_id = {} WHERE id = {}",
        other_group.id, env.tag_id
    ))
    .await;

    let shown = admin_write_target(&env.deps(), env.tag_id).await.unwrap();
    assert!(!shown.writable);
    assert_eq!(shown.reason, Some("settings_not_applied"));

    let outcome = admin_write(&env, env.tag_id, &target, RequestedValue::Num(50.0), "p2-g").await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::WriteTargetChanged(_))),
        "{:?}",
        outcome.result
    );
    assert_eq!(outcome.audit_id, None);
    assert_eq!(env.seen(), vec![], "neither connection got the write");

    // 反映した後は揃うので、新しい接続の識別子で確認し直せば書ける。
    env.commit().await;
    let shown = admin_write_target(&env.deps(), env.tag_id).await.unwrap();
    assert!(shown.writable, "{:?}", shown.reason);
    let outcome = admin_write(
        &env,
        env.tag_id,
        &shown.target,
        RequestedValue::Num(50.0),
        "p2-g2",
    )
    .await;
    outcome.result.expect("write");
    let seen = env.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].unit_id, "2");
}

/// #1525: catalog に公開しない書き込み範囲・符号化も、まとめ書きの事前ゲートで照合する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_batch_checks_the_applied_string_format() {
    let env = env().await;
    let map = env.manager.tag_map();
    let name = env.name(env.string_tag_id).await;
    for (change, matches) in [
        ("string_length = 4", true),
        ("string_length = 8", false),
        ("string_length = 4, string_encoding = 'shift_jis'", false),
    ] {
        env.sql(&format!(
            "UPDATE tags SET {change} WHERE id = {}",
            env.string_tag_id
        ))
        .await;
        let result = super::prepare_batch_entry(
            &map,
            &mut std::collections::HashMap::new(),
            &env.deps(),
            None,
            &name,
            Some(RequestedValue::Str("AB".into())),
        )
        .await;
        if matches {
            assert!(result.is_ok());
        } else {
            assert!(
                matches!(result, Err(WriteRejection::WriteTargetChanged(_))),
                "{change}"
            );
        }
    }
}

/// catalog・公開の件数・一括適用の比較・DB の関門・write-target・書込みの関門が、
/// `env.tag_id` の可否を同じく答える。DB の印は立ったまま。
async fn assert_writability_on_every_path(
    env: &Env,
    group_id: i64,
    address: &str,
    writable: bool,
    reason: Option<&str>,
) {
    let map = env.manager.tag_map();
    let entry = super::catalog_entry_by_id(&env.manager, env.tag_id).unwrap();
    assert_eq!(entry.writable, writable, "{address}: catalog");

    let in_catalog = map
        .iter()
        .filter(|e| e.ids.1 == group_id && e.writable)
        .count();
    let shown = serde_json::to_value(env.manager.group_publication(group_id).await.unwrap());
    assert_eq!(
        shown.unwrap()["writableTagCount"],
        in_catalog,
        "{address}: publication"
    );

    let mut tx = env.pool.begin().await.unwrap();
    let snapshot = crate::config_bundle::snapshot::load(&mut tx, env.manager.registry()).await;
    drop(tx);
    assert_eq!(
        snapshot.unwrap().effective_writable.contains(&(
            entry.connection.clone(),
            entry.group.clone(),
            entry.name.clone()
        )),
        writable,
        "{address}: config bundle"
    );

    let set = super::read_write_set(&env.manager, env.tag_id, None)
        .await
        .unwrap();
    assert!(set.matches_catalog(&entry), "{address}: applied");
    assert_eq!(set.gate_reason(true), reason, "{address}: DB gate");

    let target = admin_write_target(&env.deps(), env.tag_id).await.unwrap();
    assert_eq!(target.reason, reason, "{address}: write-target");
    assert_eq!(target.writable, writable, "{address}: write-target");

    let gate = super::resolve_write_target(
        &map,
        &env.deps(),
        None,
        &entry.external_name,
        Some(RequestedValue::Num(50.0)),
    )
    .await;
    assert_eq!(
        gate.err().map(|e| e.rest_error_code()),
        reason,
        "{address}: write gate"
    );
    let stored = env.manager.tags().get(env.tag_id).await.unwrap();
    assert!(stored.stored_writable, "{address}: the stored flag stays");
}

/// 以前の行の印: 読み取り専用の番地(`30001`)や解釈できない番地に `writable = 1` が残って
/// いても、catalog・公開の件数・一括適用の比較・書込みの関門・write-target が同じく
/// 「書けない」と答える(`crate::write_permission`)。DB の印そのものは変えない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_writable_flag_on_a_read_only_address_is_not_writable_on_any_path() {
    let env = env().await;
    env.write_control.enable();
    let group_id = super::catalog_entry_by_id(&env.manager, env.tag_id)
        .unwrap()
        .ids
        .1;

    for (address, enabled, writable, reason) in [
        ("40001", 1, true, None),
        ("30001", 1, false, Some("not_writable")),
        // 解釈できない番地の行は、有効なままだと収集の計画が断るので無効にしておく。
        ("bogus", 0, false, Some("not_writable")),
    ] {
        env.sql(&format!(
            "UPDATE tags SET address = '{address}', enabled = {enabled}, writable = 1 \
             WHERE id = {}",
            env.tag_id
        ))
        .await;
        env.commit().await;
        assert_writability_on_every_path(&env, group_id, address, writable, reason).await;
    }

    let target = env.target(env.tag_id).await;
    let outcome = admin_write(&env, env.tag_id, &target, RequestedValue::Num(50.0), "old").await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::NotWritable)),
        "{:?}",
        outcome.result
    );
    assert_eq!(env.seen(), vec![], "nothing reached any device");
}

/// 受入 2(docs/simple-tag-setup-design.md §8): 書込みを許可しないグループのタグは、番地も
/// 印も書けるままでも、どの経路でも「書けない」。許可すると、どの経路でも書ける。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_2_a_group_that_is_off_is_not_writable_on_any_path() {
    let env = env().await;
    env.write_control.enable();
    let group_id = super::catalog_entry_by_id(&env.manager, env.tag_id)
        .unwrap()
        .ids
        .1;
    for (writable, reason) in [(false, Some("not_writable")), (true, None)] {
        env.manager
            .set_group_write_for_test(group_id, writable)
            .await
            .unwrap();
        assert_writability_on_every_path(&env, group_id, "40001", writable, reason).await;
    }
}

/// 書込みの能力が無いドライバ(読み取り専用の WASM など)は、番地が書ける領域でも
/// どの経路でも「書けない」。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_driver_without_the_write_capability_is_not_writable_on_any_path() {
    let env = env_with(FakePlcDriver::new("modbus-tcp").read_only()).await;
    env.write_control.enable();
    let group_id = super::catalog_entry_by_id(&env.manager, env.tag_id)
        .unwrap()
        .ids
        .1;
    assert_writability_on_every_path(&env, group_id, "40001", false, Some("not_writable")).await;

    let target = env.target(env.tag_id).await;
    let outcome = admin_write(&env, env.tag_id, &target, RequestedValue::Num(50.0), "ro").await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::NotWritable)),
        "{:?}",
        outcome.result
    );
    assert_eq!(env.seen(), vec![], "nothing reached any device");
}
