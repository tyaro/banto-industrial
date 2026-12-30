//! T12 の統合テスト(docs/archive/ux-plan.md §4「PLC 接続テストボタン」、
//! `apps/banto-hub/core/src/rest.rs`の`plc_connections_test`ハンドラ)。
//!
//! `tests/t9_simulation.rs`/`tests/integration.rs`と同じ理由(各`tests/*.rs`は
//! 独立したクレートとしてコンパイルされ、private helper を共有できない)で
//! `fast_options`/`wait_until`/`TestApp`/`test_app`/`get_json`/`admin_write`
//! 相当をこのファイル内に複製している(`t9_simulation.rs`のものをベースに
//! した)。`TempEnv`は`tests/common/mod.rs`に集約済み(2026-08-08、テスト
//! 一時ディレクトリリークの根治)。broker 経由 SLMP 接続のセットアップは
//! `tests/integration.rs`の`e2e_slmp_session_survives_a_reapply_via_broker`を
//! 参考にしている。
//!
//! テスト構成:
//! 1. Modbus 成功(シミュレータへ疎通)
//! 2. Modbus 失敗(閉じたポート、kind は "tcp" か "timeout" のどちらかを許容)
//! 3. SLMP 成功(直接ダイヤル、connectionId なし)
//! 4. SLMP 成功(broker 経由の既存セッション再利用、2本目をダイヤルしない
//!    ことを`connection_count()`の不変性で確認)
//! 5. Modbus 成功(broker 経由の既存セッション再利用、2本目のソケットを
//!    張らないことを`banto_plc::modbus::simulator::Simulator::connection_count()`
//!    の不変性で確認 - #337、2026-09-08 オーナー決定)
//! 6. virtual 拒否
//! 7. simulation 拒否
//! 8. 権限(viewer は 403、CSRF ヘッダ無しは拒否)
//! 9. R2b-6b: `GET /api/drivers`(機器のドライバだけがレジストリの順に載る・JSON の形・
//!    未認証は 401・viewer は読める)

// #1409: WASM の試験（feature `wasm-test-fixtures`）だけが使う補助は、feature なしでは未使用になる。
#![cfg_attr(not(feature = "wasm-test-fixtures"), allow(dead_code, unused_imports))]

use banto_hub_core::db::Db;
use banto_hub_core::rest::user_session_lookup;
use banto_server::SessionValidation;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use axum::Router;
use banto_collect::{BackoffConfig, CollectorOptions};
use banto_driver_api::{
    AddressError, Capabilities, DriverAddress, DriverBase, DriverDescriptor, DriverEntry, DriverId,
    DriverRegistry, FatalError, FieldError, FieldKind, FrameConnection, FrameDriver, SettingField,
    Settings, SettingsSchema, TagKind,
};
use banto_hub_core::api_keys::ApiKeysService;
use banto_hub_core::audit::AuditLogService;
use banto_hub_core::broker_glue::{BrokerSimRegistry, HubSessions};
use banto_hub_core::computed::{ComputedEngine, ServerTagStore};
use banto_hub_core::controller::{CollectionController, CollectionState, RunMode};
use banto_hub_core::db::init_db;
use banto_hub_core::grpc::{GrpcServer, GrpcService};
use banto_hub_core::hub::CollectorManager;
use banto_hub_core::local_admin::LocalAdminService;
use banto_hub_core::rest::{api_router, api_router_with_controller};
use banto_hub_core::settings::SettingsService;
use banto_hub_core::users::{Role, UsersService};
use banto_hub_core::write_audit::WriteAuditService;
use banto_hub_core::write_control::WriteControl;
use banto_plc::modbus::simulator::Simulator as ModbusSimulator;
use banto_plc::slmp::simulator::Simulator as SlmpSimulator;
use banto_server::{AuthState, Identity};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, ConnectionSettingsInput, PlcConnectionInput,
    PlcConnectionService, TagInput, TagService,
};
use banto_tstore::SystemClock;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::sync::broadcast;
use tower::ServiceExt;

mod common;
use common::TempEnv;

const CLIENT_HEADER: (&str, &str) = ("X-Banto-Client", "banto");

/// Temp-dir prefix passed to `TempEnv::new` (see `tests/common/mod.rs`).
const TEMP_ENV_PREFIX: &str = "banto-hub-t12-it";

/// 組み込み Modbus の文法・設定を使い、秘密の欄だけを足すテスト専用ドライバ。
struct TestSecretDriver {
    descriptor: DriverDescriptor,
    delegate: DriverEntry,
    required: bool,
    inputs: Arc<std::sync::Mutex<Vec<Option<String>>>>,
}

impl DriverBase for TestSecretDriver {
    fn descriptor(&self) -> &DriverDescriptor {
        &self.descriptor
    }
    fn validate_config(&self, settings: &Settings) -> Vec<FieldError> {
        self.delegate.base().validate_config(settings)
    }
    fn secret_keys(&self) -> Vec<String> {
        vec!["token".into()]
    }
    fn settings_schema(&self) -> SettingsSchema {
        let mut schema = self.delegate.base().settings_schema();
        let field = SettingField::new("token", "トークン", FieldKind::secret());
        schema.fields.push(if self.required {
            field.required()
        } else {
            field
        });
        schema
    }
    fn parse_address(&self, text: &str, kind: &TagKind) -> Result<DriverAddress, AddressError> {
        self.delegate.base().parse_address(text, kind)
    }
    fn offset_address(&self, text: &str, kind: &TagKind, n: i64) -> Result<String, AddressError> {
        self.delegate.base().offset_address(text, kind, n)
    }
    fn address_help(&self) -> String {
        self.delegate.base().address_help()
    }
}

impl FrameDriver for TestSecretDriver {
    fn create_connection(
        &self,
        settings: &Settings,
    ) -> Result<Box<dyn FrameConnection>, FatalError> {
        self.inputs
            .lock()
            .unwrap()
            .push(settings.get("token").map(str::to_owned));
        match self.delegate.kind() {
            banto_driver_api::DriverKind::Frame(driver) => driver.create_connection(settings),
            _ => unreachable!("fixture delegates to a frame driver"),
        }
    }
}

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

fn slmp_conn_input(name: &str, port: u16) -> PlcConnectionInput {
    PlcConnectionInput {
        name: name.to_string(),
        protocol: "slmp".to_string(),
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

/// [`slmp_conn_input`]の Modbus TCP 版(`tests/integration.rs`の`conn_input`と
/// 同じ形) - ケース5(broker セッション再利用)で収集を成立させるために使う。
fn modbus_conn_input(name: &str, port: u16) -> PlcConnectionInput {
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
        writable: true,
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
        writable: Some(false),
        write_kind: None,
        tag_kind: "plc".to_string(),
        expression: None,
        retain: false,
        expected_revision: None,
    }
}

struct TestApp {
    router: Router,
    admin_token: String,
    /// Clone of the `AuthState` the router was built with (before it was
    /// moved into `api_router`) - `AuthState` is `Clone` and both clones
    /// share the same underlying session store, so logging in additional
    /// users (e.g. the viewer in the RBAC test) through this clone produces
    /// tokens the router actually recognizes.
    auth: AuthState,
    users: UsersService,
    pool: SqlitePool,
    manager: Arc<CollectorManager>,
    /// T2-2/T12: exposed so a test can assert broker session identity
    /// directly (`connection_count`) - here to prove the connection-test
    /// endpoint's broker-reuse path does not dial a second session.
    sessions: Arc<HubSessions>,
    write_control: Arc<WriteControl>,
    /// 全シミュレーション運転を始めるための収集コントローラー。`Some` なのは
    /// [`test_app_with_sim_controller`] だけ（そのときルーターも同じコントローラーの
    /// 本番構成になる）。それ以外は従来どおり互換ルーターで、`None`。
    controller: Option<Arc<CollectionController>>,
    /// 試験が収集を起こす入口（製品と同じ `CollectionController`）。`controller` が
    /// `Some` のときは同じもの、`None` のときはルーターに渡さない専用のもの。
    runner: Arc<CollectionController>,
    /// Inputs received by this app's secret-driver fixture, never shared across tests.
    secret_inputs: Arc<std::sync::Mutex<Vec<Option<String>>>>,
    _env: TempEnv,
}

impl TestApp {
    /// 登録の後に catalog を commit して、通常運転（`Configured`）で収集を
    /// 起こす（製品の「設定を保存 → 収集開始」と同じ順）。
    /// 起動に失敗すると `start` は `Ok(Faulted)` を返すので、`Running` まで確かめる。
    async fn commit_and_start(&self) {
        self.runner
            .commit_catalog_and_apply_live()
            .await
            .expect("commit catalog after seeding");
        let status = self
            .runner
            .start(RunMode::Configured)
            .await
            .expect("収集を開始できる");
        assert_eq!(status.state, CollectionState::Running, "{status:?}");
    }
}

// See `tests/common/mod.rs`'s module doc ("Why `TestApp` also needs
// `shutdown_test_app`") for why this is required, not optional.
impl Drop for TestApp {
    fn drop(&mut self) {
        common::shutdown_test_app(&self.manager, &self.pool);
    }
}

async fn test_app(label: &str) -> TestApp {
    test_app_with_drivers(label, false, None).await
}

async fn test_app_with_secret_driver(label: &str, with_secret_driver: bool) -> TestApp {
    test_app_with_drivers(label, with_secret_driver, None).await
}

#[cfg(feature = "wasm-test-fixtures")]
async fn test_app_with_wasm(label: &str, component: &[u8]) -> TestApp {
    test_app_with_manifest(
        label,
        include_bytes!("../../../../crates/banto-driver-wasm/tests/manifest.json"),
        component,
    )
    .await
}

#[cfg(feature = "wasm-test-fixtures")]
async fn test_app_with_manifest(label: &str, manifest: &[u8], component: &[u8]) -> TestApp {
    test_app_with_drivers(
        label,
        false,
        Some(WasmFixture::ReadOnly {
            manifest,
            component,
        }),
    )
    .await
}

#[cfg(feature = "wasm-test-fixtures")]
async fn test_app_with_controlled_write_manifest(
    label: &str,
    manifest: &[u8],
    component: &[u8],
) -> TestApp {
    test_app_with_drivers(
        label,
        false,
        Some(WasmFixture::ControlledWrite {
            manifest,
            component,
        }),
    )
    .await
}

#[cfg(feature = "wasm-test-fixtures")]
async fn test_app_with_controlled_q_write_manifest(
    label: &str,
    manifest: &[u8],
    component: &[u8],
) -> TestApp {
    test_app_with_drivers(
        label,
        false,
        Some(WasmFixture::ControlledQWrite {
            manifest,
            component,
        }),
    )
    .await
}

#[cfg(feature = "wasm-test-fixtures")]
async fn test_app_with_operational_write_manifest(
    label: &str,
    manifest: &[u8],
    component: &[u8],
) -> TestApp {
    test_app_with_drivers(
        label,
        false,
        Some(WasmFixture::OperationalWrite {
            manifest,
            component,
        }),
    )
    .await
}

/// [test_app_with_operational_write_manifest] と同じ WASM の登録で、ルーターを
/// 本番構成（`api_router_with_controller`）にして収集コントローラーを返す。
/// 全シミュレーション運転（#695）の試験用。
#[cfg(feature = "wasm-test-fixtures")]
async fn test_app_with_sim_controller(label: &str, manifest: &[u8], component: &[u8]) -> TestApp {
    test_app_with_drivers_and_options(
        label,
        false,
        Some(WasmFixture::OperationalWriteSimController {
            manifest,
            component,
        }),
        fast_options(),
    )
    .await
}

#[cfg(feature = "wasm-test-fixtures")]
async fn test_app_with_controlled_r_test_manifest(
    label: &str,
    manifest: &[u8],
    component: &[u8],
) -> TestApp {
    let mut options = fast_options();
    options.connect_timeout = Duration::from_secs(3);
    options.response_timeout = Duration::from_secs(3);
    test_app_with_drivers_and_options(
        label,
        false,
        Some(WasmFixture::ControlledRTest {
            manifest,
            component,
        }),
        options,
    )
    .await
}

#[cfg_attr(not(feature = "wasm-test-fixtures"), allow(dead_code))]
enum WasmFixture<'a> {
    ReadOnly {
        manifest: &'a [u8],
        component: &'a [u8],
    },
    ControlledWrite {
        manifest: &'a [u8],
        component: &'a [u8],
    },
    ControlledQWrite {
        manifest: &'a [u8],
        component: &'a [u8],
    },
    OperationalWrite {
        manifest: &'a [u8],
        component: &'a [u8],
    },
    ControlledRTest {
        manifest: &'a [u8],
        component: &'a [u8],
    },
    /// [WasmFixture::OperationalWrite] と同じ登録＋本番構成のルーター。
    OperationalWriteSimController {
        manifest: &'a [u8],
        component: &'a [u8],
    },
}

#[cfg(feature = "wasm-test-fixtures")]
fn register_wasm_fixture(registry: &mut DriverRegistry, wasm_component: WasmFixture<'_>) {
    match wasm_component {
        WasmFixture::ReadOnly {
            manifest,
            component,
        } => {
            banto_drivers::register_wasm(registry, manifest, component)
                .expect("register WASM frame driver");
        }
        WasmFixture::ControlledWrite {
            manifest,
            component,
        } => {
            let driver =
                banto_driver_wasm::WasmDriver::load_controlled_write_fixture(manifest, component)
                    .expect("load controlled WASM write fixture");
            registry.register(DriverEntry::frame(driver)).unwrap();
        }
        WasmFixture::ControlledQWrite {
            manifest,
            component,
        } => {
            let driver =
                banto_driver_wasm::WasmDriver::load_controlled_q_test_fixture(manifest, component)
                    .expect("load isolated Q25PRH loopback write fixture");
            registry.register(DriverEntry::frame(driver)).unwrap();
        }
        WasmFixture::OperationalWrite {
            manifest,
            component,
        }
        | WasmFixture::OperationalWriteSimController {
            manifest,
            component,
        } => {
            banto_drivers::register_wasm_operational_write(registry, manifest, component)
                .expect("load isolated operational write guest");
        }
        WasmFixture::ControlledRTest {
            manifest,
            component,
        } => {
            let driver =
                banto_driver_wasm::WasmDriver::load_controlled_r_test_fixture(manifest, component)
                    .expect("load the isolated R test WASM write fixture");
            registry.register(DriverEntry::frame(driver)).unwrap();
        }
    }
}

#[cfg(not(feature = "wasm-test-fixtures"))]
fn register_wasm_fixture(_registry: &mut DriverRegistry, _wasm_component: WasmFixture<'_>) {
    unreachable!("WASM fixtures need --features wasm-test-fixtures");
}

async fn test_app_with_drivers(
    label: &str,
    with_secret_driver: bool,
    wasm_component: Option<WasmFixture<'_>>,
) -> TestApp {
    test_app_with_drivers_and_options(label, with_secret_driver, wasm_component, fast_options())
        .await
}

async fn test_app_with_drivers_and_options(
    label: &str,
    with_secret_driver: bool,
    wasm_component: Option<WasmFixture<'_>>,
    options: CollectorOptions,
) -> TestApp {
    let with_sim_controller = matches!(
        &wasm_component,
        Some(WasmFixture::OperationalWriteSimController { .. })
    );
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
    let admin_token = auth
        .login("testadmin", "password123")
        .await
        .expect("admin login");
    let auth_for_test = auth.clone();

    let mut drivers = common::hub_drivers();
    if let Some(wasm_component) = wasm_component {
        register_wasm_fixture(Arc::get_mut(&mut drivers.registry).unwrap(), wasm_component);
    }
    let secret_inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
    if with_secret_driver {
        let delegate = drivers.registry.get("modbus-tcp").unwrap().clone();
        for (id, required) in [("secret-test", true), ("optional-secret-test", false)] {
            Arc::get_mut(&mut drivers.registry)
                .unwrap()
                .register(DriverEntry::frame(Arc::new(TestSecretDriver {
                    descriptor: DriverDescriptor::new(
                        DriverId::new(id).unwrap(),
                        "0.0.0-test",
                        "Secret のテスト",
                        Capabilities::READ_WRITE,
                    ),
                    delegate: delegate.clone(),
                    required,
                    inputs: secret_inputs.clone(),
                })))
                .unwrap();
        }
    }
    let sessions = Arc::new(HubSessions::with_secret_opener(
        banto_broker::BackoffConfig::default(),
        drivers,
        Arc::new(banto_hub_core::secrets::ConnectionSecretOpener::new(
            pool.clone(),
            banto_hub_core::secrets::ConnectionSecrets::platform_default(),
        )),
    ));
    let sim_registry = Arc::new(BrokerSimRegistry::new());
    let computed = Arc::new(ComputedEngine::new(Arc::new(ServerTagStore::new())));
    let manager = Arc::new(CollectorManager::new(
        pool.clone(),
        env.data_dir(),
        Arc::new(SystemClock),
        options,
        sessions.clone(),
        sim_registry,
        computed,
    ));
    manager
        .commit_catalog(&banto_collect::RegistrySnapshot::load(&pool).await.unwrap())
        .await
        .expect("initial catalog commit");

    let (events_tx, _rx) = broadcast::channel(16);
    let write_control = Arc::new(WriteControl::new(false));
    let write_audit = WriteAuditService::new(pool.clone());
    let mqtt = Arc::new(banto_hub_core::mqtt::MqttPublisher::new(manager.clone()));
    let api_keys = ApiKeysService::new(pool.clone());
    let controller =
        with_sim_controller.then(|| Arc::new(CollectionController::new(manager.clone())));
    let runner = controller
        .clone()
        .unwrap_or_else(|| Arc::new(CollectionController::new(manager.clone())));
    let mut grpc_service = GrpcService::new(
        manager.clone(),
        api_keys.clone(),
        audit.clone(),
        write_audit.clone(),
        write_control.clone(),
    );
    if let Some(controller) = &controller {
        grpc_service = grpc_service.with_controller(controller.clone());
    }
    let grpc_server = Arc::new(GrpcServer::new(grpc_service));

    let settings = SettingsService::new(Db::Sqlite(pool.clone()));
    let local_admin = LocalAdminService::load(settings, users.clone(), auth.clone())
        .await
        .expect("LocalAdminService::load");
    local_admin
        .lock_down()
        .await
        .expect("lock_down the test environment");

    let router = if let Some(controller) = &controller {
        api_router_with_controller(
            users.clone(),
            audit,
            manager.plc_connections(),
            manager.collection_groups(),
            manager.tags(),
            api_keys,
            manager.clone(),
            controller.clone(),
            auth,
            local_admin,
            events_tx,
            write_control.clone(),
            write_audit,
            mqtt,
            grpc_server,
            banto_hub_core::profile_paths::DEFAULT_PROFILE_ID.to_string(),
        )
    } else {
        api_router(
            users.clone(),
            audit,
            manager.plc_connections(),
            manager.collection_groups(),
            manager.tags(),
            api_keys,
            manager.clone(),
            auth,
            local_admin,
            events_tx,
            write_control.clone(),
            write_audit,
            mqtt,
            grpc_server,
            banto_hub_core::profile_paths::DEFAULT_PROFILE_ID.to_string(),
        )
    };

    TestApp {
        router,
        admin_token,
        auth: auth_for_test,
        users,
        pool,
        manager,
        sessions,
        write_control,
        runner,
        controller,
        secret_inputs,
        _env: env,
    }
}

/// admin 管理系エンドポイント用(CSRF ヘッダ必須)。
async fn admin_write(
    router: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method(method)
                .uri(path)
                .header("Authorization", format!("Bearer {token}"))
                .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn admin_get(router: &Router, path: &str, token: &str) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::builder()
                .uri(path)
                .header("Authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// ケース7後半(CSRF ヘッダ無し)専用 - `admin_write`と違い
/// `X-Banto-Client`ヘッダを意図的に付けない。
async fn write_without_csrf_header(
    router: &Router,
    path: &str,
    token: &str,
    body: Value,
) -> StatusCode {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri(path)
                .header("Authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    response.status()
}

/// `POST /api/plc-connections/test`のペイロード(R2b-6b の `PlcConnectionTestPayload`:
/// `{ protocol, simulation, settings, connectionId? }`。`settings` はドライバのスキーマの
/// 欄で、`unit_id` は Modbus だけ)。
fn test_payload(protocol: &str, host: &str, port: u16, simulation: bool) -> Value {
    let settings = if protocol == "modbus-tcp" {
        json!({ "host": host, "port": port, "unit_id": 1 })
    } else {
        json!({ "host": host, "port": port })
    };
    json!({ "protocol": protocol, "simulation": simulation, "settings": settings })
}

// ---------------------------------------------------------------------------
// 1. Modbus 成功
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn modbus_test_reports_ok_for_a_reachable_simulator() {
    let app = test_app("t12-modbus-ok").await;
    let sim = ModbusSimulator::start().await;

    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        test_payload("modbus-tcp", "127.0.0.1", sim.addr.port(), false),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], true, "{body:?}");
    assert!(body["error"].is_null(), "{body:?}");
    assert!(body["elapsedMs"].is_u64(), "{body:?}");
}

// ---------------------------------------------------------------------------
// 2. Modbus 失敗(閉じたポート)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn modbus_test_reports_failure_for_an_unreachable_port() {
    let app = test_app("t12-modbus-fail").await;

    // `TcpListener::bind`してすぐ drop すると、直後は高確率で閉じたポートに
    // なる(ux-plan.md実装指示のとおり)。
    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("local_addr").port()
    };

    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        test_payload("modbus-tcp", "127.0.0.1", closed_port, false),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], false, "{body:?}");
    let kind = body["error"]["kind"].as_str().expect("error.kind");
    assert!(
        kind == "tcp" || kind == "timeout",
        "expected tcp or timeout, got {kind} ({body:?})"
    );
}

// ---------------------------------------------------------------------------
// 3. SLMP 成功(直接ダイヤル、connectionId なし)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slmp_test_direct_dial_reports_ok_without_connection_id() {
    let app = test_app("t12-slmp-direct-ok").await;
    let sim = SlmpSimulator::start().await;

    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        test_payload("slmp", "127.0.0.1", sim.addr.port(), false),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], true, "{body:?}");
    assert!(body["error"].is_null(), "{body:?}");
    // 省略時は移行前と同じ R フレーム（ワードのサブコマンド 0x0002）。
    assert_eq!(sim.last_subcommand(), Some(0x0002), "{body:?}");

    sim.stop();
}

/// #605: 直接ダイヤルはフォームの CPU 種別をフレームに載せる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slmp_test_direct_dial_uses_the_requested_cpu_type() {
    let app = test_app("t12-slmp-cpu").await;
    for (cpu, sub) in [("R", 0x0002u16), ("Q", 0x0000u16)] {
        let sim = SlmpSimulator::start().await;
        let mut payload = test_payload("slmp", "127.0.0.1", sim.addr.port(), false);
        payload["settings"]["cpu_type"] = json!(cpu);
        let (status, body) = admin_write(
            &app.router,
            "POST",
            "/api/plc-connections/test",
            &app.admin_token,
            payload,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cpu} {body:?}");
        assert_eq!(body["ok"], true, "{cpu} {body:?}");
        assert_eq!(sim.last_subcommand(), Some(sub), "{cpu}");
        sim.stop();
    }
}

/// R2b-6b（設計 §5）: 接続テストの `settings` はフォームの値だけで組む。`cpu_type` を省くと、
/// `connectionId` の保存済み接続が Q でも、スキーマの既定（iQ-R）でフレームを組む（#790 の
/// 「保存済みの CPU を引き継ぐ」は MCP の平らな形のアダプタだけに残した）。収集していない
/// 接続（共有セッションが無い）なので直接ダイヤルの経路を通る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slmp_test_direct_dial_takes_the_omitted_cpu_from_the_schema_default() {
    let app = test_app("t12-slmp-cpu-inherit").await;
    let sim = SlmpSimulator::start().await;
    let service = PlcConnectionService::new(app.pool.clone());
    let mut input = slmp_conn_input("lineq", sim.addr.port());
    input.cpu_type = Some("Q".to_string());
    let slmp_q = service.create(input).await.unwrap();
    let modbus = service
        .create(modbus_conn_input("modbus", sim.addr.port()))
        .await
        .unwrap();
    assert!(
        app.sessions.handle_for(slmp_q.id).is_none(),
        "収集していない"
    );

    for (id, sub, why) in [
        (slmp_q.id, 0x0002u16, "保存済みが Q でもスキーマの既定 R"),
        (modbus.id, 0x0002u16, "プロトコルが違ってもスキーマの既定 R"),
    ] {
        let mut payload = test_payload("slmp", "127.0.0.1", sim.addr.port(), false);
        payload["connectionId"] = json!(id);
        let (status, body) = admin_write(
            &app.router,
            "POST",
            "/api/plc-connections/test",
            &app.admin_token,
            payload,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{why} {body:?}");
        assert_eq!(body["ok"], true, "{why} {body:?}");
        assert_eq!(sim.last_subcommand(), Some(sub), "{why}");
    }
    sim.stop();
}

/// #605: 未知の CPU 種別はダイヤルせず拒否する（R への黙ったフォールバックではない）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slmp_test_rejects_an_unknown_cpu_type() {
    let app = test_app("t12-slmp-cpu-unknown").await;
    let mut payload = test_payload("slmp", "127.0.0.1", 1, false);
    payload["settings"]["cpu_type"] = json!("L");
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], false, "{body:?}");
    assert_eq!(body["error"]["kind"], "protocol", "{body:?}");
}

// ---------------------------------------------------------------------------
// 4. SLMP 成功(broker 経由の既存セッション再利用、2本目をダイヤルしない)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slmp_test_reuses_existing_broker_session_without_dialing_a_second_connection() {
    let app = test_app("t12-slmp-broker-reuse").await;
    let sim = SlmpSimulator::start().await;

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("t1", group.id, "D100", "u16"))
        .await
        .unwrap();
    app.commit_and_start().await;

    // Wait for the broker session to actually come up (mirrors
    // `tests/integration.rs::e2e_slmp_session_survives_a_reapply_via_broker`).
    let mut status_watch = app
        .sessions
        .status_watch(conn.id)
        .expect("a broker session should exist for this connection after the collection starts");
    status_watch
        .wait_for(|s| *s == banto_broker::BrokerConnectionStatus::Connected)
        .await
        .expect("broker session should report Connected");

    assert_eq!(app.sessions.connection_count(), 1);

    // Test the connection with `connectionId` set - this must reuse the
    // existing broker session rather than dialing a second one (the whole
    // point of T12's broker-reuse design: the real R08ENCPU only accepts one
    // concurrent SLMP session per port, and this connection's port already
    // has the broker's own session on it).
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        json!({ "protocol": "slmp", "simulation": false, "connectionId": conn.id, "settings": { "host": "127.0.0.1", "port": sim.addr.port() } }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], true, "{body:?}");
    assert!(body["error"].is_null(), "{body:?}");

    // No second session was dialed.
    assert_eq!(
        app.sessions.connection_count(),
        1,
        "the connection test must reuse the existing broker session, not open a second one"
    );

    sim.stop();
}

/// #605: 保存済みセッションが Q のとき、フォームの CPU が R なら、セッションの
/// 読み（Q のフレーム）をフォームの値の結果として返さない。2 本目もダイヤルせず
/// （1 本しか受けない機器の誤診を避ける）、「保存してからテストしてください」と
/// 返す。同じ CPU（Q）なら従来どおりセッションを再利用して読む。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slmp_test_refuses_a_session_whose_cpu_differs_from_the_form() {
    let app = test_app("t12-slmp-session-cpu").await;
    let sim = SlmpSimulator::start().await;

    let mut input = slmp_conn_input("lineq", sim.addr.port());
    input.cpu_type = Some("Q".to_string());
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(input)
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("t1", group.id, "D100", "u16"))
        .await
        .unwrap();
    app.commit_and_start().await;
    let mut status_watch = app
        .sessions
        .status_watch(conn.id)
        .expect("a broker session should exist");
    status_watch
        .wait_for(|s| *s == banto_broker::BrokerConnectionStatus::Connected)
        .await
        .expect("broker session should report Connected");
    assert_eq!(app.sessions.connection_count(), 1);

    let post = |cpu: &'static str| {
        let router = app.router.clone();
        let token = app.admin_token.clone();
        let port = sim.addr.port();
        let id = conn.id;
        async move {
            admin_write(
                &router,
                "POST",
                "/api/plc-connections/test",
                &token,
                json!({ "protocol": "slmp", "simulation": false, "connectionId": id, "settings": { "host": "127.0.0.1", "port": port, "cpu_type": cpu } }),
            )
            .await
        }
    };

    let (status, body) = post("R").await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], false, "{body:?}");
    assert_eq!(body["error"]["kind"], "protocol", "{body:?}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("保存してからテスト"), "{message}");
    assert_eq!(app.sessions.connection_count(), 1, "2 本目をダイヤルしない");

    let (status, body) = post("Q").await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], true, "{body:?}");
    assert_eq!(sim.last_subcommand(), Some(0x0000), "Q のフレームで読む");
    assert_eq!(app.sessions.connection_count(), 1);

    sim.stop();
}

/// 収集中の共有セッションが張れている状態にして、接続 id を返す（SLMP / Modbus 共通）。
async fn start_collecting(app: &TestApp, input: PlcConnectionInput) -> i64 {
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(input)
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    let (address, data_type) = if conn.protocol == "slmp" {
        ("D100", "u16")
    } else {
        ("40001", "u16")
    };
    TagService::new(app.pool.clone())
        .create(tag_input("t1", group.id, address, data_type))
        .await
        .unwrap();
    app.commit_and_start().await;
    let mut status_watch = app
        .sessions
        .status_watch(conn.id)
        .expect("a broker session should exist");
    status_watch
        .wait_for(|s| *s == banto_broker::BrokerConnectionStatus::Connected)
        .await
        .expect("broker session should report Connected");
    conn.id
}

/// R2b-3a-2（Codex のレビュー）: 収集中の共有セッションと、フォームの host / port /
/// unit_id が食い違うときは、そのセッションの読みをフォームの結果として返さない。
/// 2 本目もダイヤルせず「保存してからテスト」と返す。
async fn assert_form_differing_from_the_session_is_refused(
    name: &str,
    protocol: &str,
    change: impl FnOnce(&mut serde_json::Value),
) {
    let app = test_app(name).await;
    let (port, input, _sim): (u16, PlcConnectionInput, Box<dyn std::any::Any>) =
        if protocol == "slmp" {
            let sim = SlmpSimulator::start().await;
            let port = sim.addr.port();
            (port, slmp_conn_input("line1", port), Box::new(sim))
        } else {
            let sim = ModbusSimulator::start().await;
            let port = sim.addr.port();
            (port, modbus_conn_input("line1", port), Box::new(sim))
        };
    let id = start_collecting(&app, input).await;
    let before = app.sessions.connection_count();
    // The form matches the saved row (Modbus: the saved `low_high`, not the schema default).
    let mut payload = if protocol == "slmp" {
        json!({ "protocol": protocol, "simulation": false, "connectionId": id,
                "settings": { "host": "127.0.0.1", "port": port } })
    } else {
        json!({ "protocol": protocol, "simulation": false, "connectionId": id,
                "settings": { "host": "127.0.0.1", "port": port, "unit_id": 1,
                              "word_order": "low_high" } })
    };
    change(&mut payload);
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], false, "{body:?}");
    assert_eq!(body["error"]["kind"], "protocol", "{body:?}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("保存してからテスト"), "{message}");
    assert_eq!(
        app.sessions.connection_count(),
        before,
        "2 本目をダイヤルしない"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_refuses_a_session_whose_host_differs_from_the_form() {
    assert_form_differing_from_the_session_is_refused("t12-session-host", "slmp", |p| {
        p["settings"]["host"] = json!("127.0.0.2");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_refuses_a_session_whose_port_differs_from_the_form() {
    assert_form_differing_from_the_session_is_refused("t12-session-port", "slmp", |p| {
        let port = p["settings"]["port"].as_u64().unwrap();
        p["settings"]["port"] = json!(port + 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn modbus_test_refuses_a_session_whose_unit_id_differs_from_the_form() {
    assert_form_differing_from_the_session_is_refused("t12-session-unit", "modbus-tcp", |p| {
        p["settings"]["unit_id"] = json!(2);
    })
    .await;
}

// ---------------------------------------------------------------------------
// 5. Modbus 成功(broker 経由の既存セッション再利用、2本目のソケットを張らない)
// ---------------------------------------------------------------------------

/// #337(2026-09-08 オーナー決定): Modbus TCP の収集読み取りも broker
/// セッションへ相乗りするようになり、Modbus も1接続=1ソケットになった。
/// しかし接続テストボタン(`test_modbus_connection`)だけは既存 broker
/// セッションを再利用せず毎回新規ダイヤルしていたため、KM-D1-ETN のような
/// 1対1接続しか受け付けない機器では、収集稼働中に接続テストを押すと2本目が
/// 拒否され、収集は正常なのに「失敗」と誤診断されていた。
///
/// このテストは「収集を実際に稼働させた状態(broker セッションが生きている
/// 状態)で接続テストを実行しても、
/// `banto_plc::modbus::simulator::Simulator::connection_count()`(累計受理
/// ソケット数)が増えない」ことを直接確認する - `app.sessions.connection_count()`
/// (ケース4の SLMP テストが使う broker 側の指標)は直結クライアントの
/// ダイヤルを検出できないため、ここでは実ソケット数を数えるシミュレータ側の
/// カウンタを使う([`tests/integration.rs`]の
/// `modbus_collection_uses_exactly_one_socket`と同じ考え方)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn modbus_test_reuses_existing_broker_session_without_dialing_a_second_socket() {
    let app = test_app("t12-modbus-broker-reuse").await;
    let sim = ModbusSimulator::start().await;

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(modbus_conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "40001", "u16"))
        .await
        .unwrap();
    app.commit_and_start().await;

    // broker セッションが実際に張られる(= 収集が稼働している)のを待つ
    // (ケース4の SLMP テストと同じ手順)。
    let mut status_watch = app
        .sessions
        .status_watch(conn.id)
        .expect("a broker session should exist for this connection after the collection starts");
    status_watch
        .wait_for(|s| *s == banto_broker::BrokerConnectionStatus::Connected)
        .await
        .expect("broker session should report Connected");

    // collection should hold one socket
    assert_connection_count(&sim, 1).await;

    // 接続テストを実行 - `connectionId`を渡し、既存 broker セッションを
    // 再利用させる。
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        json!({ "protocol": "modbus-tcp", "simulation": false, "connectionId": conn.id,
                "settings": { "host": "127.0.0.1", "port": sim.addr.port(), "unit_id": 1,
                              "word_order": "low_high" } }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], true, "{body:?}");
    assert!(body["error"].is_null(), "{body:?}");

    // 本命: シミュレータが受理した接続の累計が収集開始時のまま(1本)である
    // こと。修正前はここが2になる(broker セッション + 接続テスト用の直結
    // クライアント)。
    assert_eq!(
        sim.connection_count(),
        1,
        "the connection test must reuse the existing broker session, not open a second socket (#337)"
    );

    sim.stop();
}

/// The canonical component is supplied explicitly after the test host builds
/// it. This runs the ordinary REST connection test through the broker's
/// FrameSession and controlled local Modbus TCP, without a second socket for
/// an active connection.
#[cfg(feature = "wasm-test-fixtures")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "set BANTO_COMPONENT_WASM to a built canonical component"]
async fn wasm_fc3_connection_test_direct_reuse_and_changed_settings() {
    let component = std::fs::read(std::env::var("BANTO_COMPONENT_WASM").expect("component path"))
        .expect("component bytes");
    let app = test_app_with_wasm("t12-wasm-fc3", &component).await;
    let sim = ModbusSimulator::start().await;
    sim.set_holding_registers(0, &[42, 0x1234, 0xabcd]);
    let settings = json!({
        "host": "127.0.0.1", "port": sim.addr.port(), "unit_id": 1,
        "word_order": "low_high"
    });
    let payload = json!({
        "protocol": "modbus-fc3-wasm", "simulation": false, "settings": settings
    });

    // No connectionId: the common test path dials, reads probe 40001, then closes.
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        payload.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], true, "{body:?}");
    assert_eq!(sim.connection_count(), 1);

    let saved = app
        .manager
        .plc_connections()
        .create_settings(ConnectionSettingsInput {
            name: "wasm-line".into(),
            protocol: "modbus-fc3-wasm".into(),
            enabled: true,
            simulation: false,
            settings: settings.as_object().unwrap().clone(),
            secrets: Default::default(),
        })
        .await
        .expect("save WASM connection");
    // A saved id with no active broker session still takes the direct path.
    let mut matching = payload.clone();
    matching["connectionId"] = json!(saved.id);
    let (_, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        matching.clone(),
    )
    .await;
    assert_eq!(body["ok"], true, "{body:?}");
    assert_eq!(sim.connection_count(), 2);

    let group =
        CollectionGroupService::with_registry(app.pool.clone(), app.manager.registry().clone())
            .create(group_input("wasm-fast", saved.id, 100))
            .await
            .expect("create group");
    let u16_tag = app
        .manager
        .tags()
        .create(tag_input("wasm-u16", group.id, "40001", "u16"))
        .await
        .expect("create U16 tag");
    let u32_tag = app
        .manager
        .tags()
        .create(tag_input("wasm-u32", group.id, "40002", "u32"))
        .await
        .expect("create U32 tag");
    app.commit_and_start().await;
    let mut watch = app.sessions.status_watch(saved.id).expect("broker session");
    tokio::time::timeout(
        Duration::from_secs(5),
        watch.wait_for(|status| *status == banto_broker::BrokerConnectionStatus::Connected),
    )
    .await
    .expect("WASM connection timeout")
    .expect("WASM connection is connected");
    assert_eq!(sim.connection_count(), 3);

    let u16_key = format!("tag:{}", u16_tag.id);
    let u32_key = format!("tag:{}", u32_tag.id);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let u16_value = app
                .manager
                .current_values()
                .and_then(|values| values.get(&u16_key))
                .and_then(|value| value.value);
            let u32_value = app
                .manager
                .current_values()
                .and_then(|values| values.get(&u32_key))
                .and_then(|value| value.value);
            if u16_value == Some(42.0) && u32_value == Some(0xabcd_1234u32 as f64) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("WASM U16/U32 collection values");
    let (status, body) = admin_get(
        &app.router,
        "/api/v1/values/wasm-line.wasm-fast.wasm-u16",
        &app.admin_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["v"], 42.0, "{body:?}");
    assert_eq!(body["q"], "good", "{body:?}");
    let path = "/api/v1/values/wasm-line.wasm-fast.wasm-u32";
    let (status, body) = admin_get(&app.router, path, &app.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["v"], 0xabcd_1234u32 as f64, "{body:?}");
    assert_eq!(body["q"], "good", "{body:?}");
    let (status, body) =
        admin_get(&app.router, &format!("{path}/read-now"), &app.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["v"], 0xabcd_1234u32 as f64, "{body:?}");
    assert_eq!(body["q"], "good", "{body:?}");

    // Matching saved settings reuse the one active session.
    let (_, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        matching.clone(),
    )
    .await;
    assert_eq!(body["ok"], true, "{body:?}");
    assert_eq!(sim.connection_count(), 3, "must reuse the broker socket");

    // An unsaved form change cannot be tested through that old session.
    matching["settings"]["host"] = json!("127.0.0.2");
    let (_, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        matching,
    )
    .await;
    assert_eq!(body["ok"], false, "{body:?}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("保存してからテスト"));
    assert_eq!(sim.connection_count(), 3, "must not dial changed settings");
    sim.stop();
}

/// The stage-2 guest must pass through saved tag validation, collection, and
/// REST using the same numeric projection as native drivers. The component is
/// supplied explicitly; this test never registers a startup plugin.
#[cfg(feature = "wasm-test-fixtures")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "set BANTO_STAGE2_MODBUS_WASM and BANTO_STAGE2_MODBUS_MANIFEST"]
async fn wasm_fc3_eight_numeric_kinds_collect_and_serve_rest() {
    let manifest = std::fs::read(std::env::var("BANTO_STAGE2_MODBUS_MANIFEST").unwrap()).unwrap();
    let component = std::fs::read(std::env::var("BANTO_STAGE2_MODBUS_WASM").unwrap()).unwrap();
    modbus_numeric_hub_case(&manifest, &component, false).await;
}

#[cfg(feature = "wasm-test-fixtures")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "set BANTO_LOCAL_FC4_WASM and BANTO_LOCAL_FC4_MANIFEST"]
async fn wasm_fc4_eight_numeric_kinds_collect_and_serve_rest() {
    let manifest = std::fs::read(std::env::var("BANTO_LOCAL_FC4_MANIFEST").unwrap()).unwrap();
    let component = std::fs::read(std::env::var("BANTO_LOCAL_FC4_WASM").unwrap()).unwrap();
    modbus_numeric_hub_case(&manifest, &component, true).await;
}

#[cfg(feature = "wasm-test-fixtures")]
async fn modbus_numeric_hub_case(manifest: &[u8], component: &[u8], input_register: bool) {
    let app = test_app_with_manifest("t12-wasm-numeric", manifest, component).await;
    let sim = ModbusSimulator::start().await;
    let words = [
        42, 0x8000, 0x1234, 0xabcd, 0, 0x8000, 1, 0, 0, 0x0020, 0, 0, 0, 0x8000, 0, 0x3fc0, 0, 0,
        0, 0x3ff8,
    ];
    if input_register {
        for (offset, word) in words.into_iter().enumerate() {
            sim.set_input_register(u16::try_from(offset).unwrap(), word);
        }
    } else {
        sim.set_holding_registers(0, &words);
    }
    let settings = json!({
        "host": "127.0.0.1", "port": sim.addr.port(), "unit_id": 1,
        "word_order": "low_high"
    });
    let saved = app
        .manager
        .plc_connections()
        .create_settings(ConnectionSettingsInput {
            name: "numeric-line".into(),
            protocol: "modbus-fc3-wasm".into(),
            enabled: true,
            simulation: false,
            settings: settings.as_object().unwrap().clone(),
            secrets: Default::default(),
        })
        .await
        .unwrap();
    let group =
        CollectionGroupService::with_registry(app.pool.clone(), app.manager.registry().clone())
            .create(group_input("numeric-group", saved.id, 100))
            .await
            .unwrap();
    let cases = [
        ("u16", 0, 42.0),
        ("i16", 1, i16::MIN as f64),
        ("u32", 2, 0xabcd_1234u32 as f64),
        ("i32", 4, i32::MIN as f64),
        ("u64", 6, (1u64 << 53) as f64),
        ("i64", 10, i64::MIN as f64),
        ("f32", 14, 1.5),
        ("f64", 16, 1.5),
    ];
    let mut tag_ids = Vec::new();
    for (kind, start, expected) in cases {
        let register = if input_register { 300_001 } else { 400_001 };
        let tag = app
            .manager
            .tags()
            .create(tag_input(
                kind,
                group.id,
                &(register + start).to_string(),
                kind,
            ))
            .await
            .unwrap();
        assert!(!tag.stored_writable);
        tag_ids.push((kind, tag.id, expected));
    }
    app.commit_and_start().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if tag_ids.iter().all(|(_, id, expected)| {
                app.manager
                    .current_values()
                    .and_then(|values| values.get(&format!("tag:{id}")))
                    .and_then(|sample| sample.value)
                    == Some(*expected)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("eight saved WASM numeric values");
    for (kind, _, expected) in tag_ids {
        let path = format!("/api/v1/values/numeric-line.numeric-group.{kind}");
        let (status, body) = admin_get(&app.router, &path, &app.admin_token).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert_eq!(body["v"], expected, "{kind}: {body:?}");
        assert_eq!(body["q"], "good", "{kind}: {body:?}");
        let (status, body) =
            admin_get(&app.router, &format!("{path}/read-now"), &app.admin_token).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert_eq!(body["v"], expected, "{kind}: {body:?}");
    }
    assert_eq!(
        sim.connection_count(),
        1,
        "REST reads reuse the broker session"
    );
    sim.stop();
}

// ---------------------------------------------------------------------------
// 6. virtual 拒否
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn virtual_protocol_is_rejected_as_unsupported() {
    let app = test_app("t12-virtual").await;

    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        test_payload("virtual", "127.0.0.1", 1, false),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], false, "{body:?}");
    assert_eq!(body["error"]["kind"], "unsupported", "{body:?}");
}

// ---------------------------------------------------------------------------
// 7. simulation 拒否
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simulation_flag_is_rejected_as_unsupported() {
    let app = test_app("t12-simulation").await;

    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        test_payload("modbus-tcp", "127.0.0.1", 1, true),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], false, "{body:?}");
    assert_eq!(body["error"]["kind"], "unsupported", "{body:?}");
}

/// R2b-6b（設計 §5・§10）: `simulation: true` は新規（`connectionId` 無し）でも編集中
/// （保存済みの接続の id つき）でも、ダイヤルの前に断る。実機の代わりのシミュレータは
/// 1 本も受けず（ダイヤル 0 回・読み取り 0 回）。保存済みの行は実機（`simulation: false`）の
/// まま、フォームの今の値だけが SIM。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simulation_true_never_dials_for_a_new_or_an_edited_connection() {
    let app = test_app("t12-simulation-edit").await;
    let sim = ModbusSimulator::start().await;
    let saved = PlcConnectionService::new(app.pool.clone())
        .create(modbus_conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    assert!(!saved.simulation);
    for connection_id in [None, Some(saved.id)] {
        let mut payload = test_payload("modbus-tcp", "127.0.0.1", sim.addr.port(), true);
        if let Some(id) = connection_id {
            payload["connectionId"] = json!(id);
        }
        let (status, body) = admin_write(
            &app.router,
            "POST",
            "/api/plc-connections/test",
            &app.admin_token,
            payload,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert_eq!(body["ok"], false, "{body:?}");
        assert_eq!(body["error"]["kind"], "unsupported", "{body:?}");
    }
    assert_eq!(sim.connection_count(), 0, "no dial, no read");
    sim.stop();
}

/// R2b-6b（設計 §5・§10）: 編集中の接続テストは、保存済みの値ではなくフォームの値（変えた
/// ポート）で張る。保存済みの行は閉じたポートを指しているが、フォームはシミュレータの
/// ポートなので通る。収集していない接続なので直接ダイヤルの経路。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edited_connection_is_tested_with_the_form_values() {
    let app = test_app("t12-edit-values").await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);
    let saved = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("line1", closed_port))
        .await
        .unwrap();
    let sim = SlmpSimulator::start().await;
    let mut payload = test_payload("slmp", "127.0.0.1", sim.addr.port(), false);
    payload["connectionId"] = json!(saved.id);
    payload["settings"]["cpu_type"] = json!("Q");
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], true, "{body:?}");
    assert_eq!(sim.last_subcommand(), Some(0x0000), "the form's Q frame");
    sim.stop();
}

/// R2b-6b: 接続テストの `settings` はスキーマに通す。未知のキー・型違い（文字列の
/// ポート）はダイヤルせずに断り、平らな形の古い本文は 422。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_connection_test_refuses_unknown_keys_wrong_types_and_the_flat_shape() {
    let app = test_app("t12-test-schema").await;
    let sim = ModbusSimulator::start().await;
    let mut payload = test_payload("modbus-tcp", "127.0.0.1", sim.addr.port(), false);
    payload["settings"]["port"] = json!(sim.addr.port().to_string());
    payload["settings"]["cpu_type"] = json!("R");
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], false, "{body:?}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("settings.port: ") && message.contains("settings.cpu_type: "),
        "{message}"
    );
    assert_eq!(sim.connection_count(), 0, "no dial");

    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        json!({ "protocol": "modbus-tcp", "host": "127.0.0.1", "port": sim.addr.port() }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    sim.stop();
}

/// R2b-7b: 公開 REST の作成・更新・接続テストは機器ドライバの欄を
/// `settings.<key>`（スキーマの snake_case）で返す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn driver_connection_field_errors_use_settings_keys() {
    let app = test_app("t12-settings-field-errors").await;
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections",
        &app.admin_token,
        json!({
            "name": "bad-driver",
            "protocol": "modbus-tcp",
            "enabled": false,
            "settings": { "port": "502", "unit_id": 256, "unexpected": true }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    let fields: Vec<&str> = body["field_errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| error["field"].as_str().unwrap())
        .collect();
    assert_eq!(
        fields,
        [
            "settings.host",
            "settings.port",
            "settings.unit_id",
            "settings.unexpected"
        ]
    );

    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections",
        &app.admin_token,
        json!({
            "name": "driver-for-update",
            "protocol": "modbus-tcp",
            "enabled": false,
            "settings": { "host": "127.0.0.1", "port": 502, "unit_id": 1 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let id = body["id"].as_i64().unwrap();
    let (status, body) = admin_write(
        &app.router,
        "PUT",
        &format!("/api/plc-connections/{id}"),
        &app.admin_token,
        json!({
            "name": "driver-for-update",
            "protocol": "modbus-tcp",
            "enabled": false,
            "settings": { "host": "127.0.0.1", "port": 70000, "unit_id": 1 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    assert_eq!(body["field_errors"][0]["field"], "settings.port");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_required_driver_secret_is_reported_as_a_settings_field() {
    let app = test_app_with_secret_driver("t12-required-secret", true).await;
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections",
        &app.admin_token,
        json!({
            "name": "needs-token",
            "protocol": "secret-test",
            "enabled": false,
            "settings": { "host": "127.0.0.1", "port": 502, "unit_id": 1 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    assert_eq!(
        body["field_errors"][0]["field"], "settings.token",
        "{body:?}"
    );
    assert_eq!(body["field_errors"][0]["message"], "必須です", "{body:?}");

    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        json!({
            "protocol": "secret-test",
            "simulation": false,
            "settings": { "host": "127.0.0.1", "port": 502, "unit_id": 1 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], false, "{body:?}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("settings.token: 必須です"), "{message}");
}

/// 模擬 PLC は accept のタスクが動いてから接続を数えるので、接続する側が成功を
/// 返した直後はまだ増えていないことがある。期限付きで待ってから、ちょうど
/// `expected` であることを確かめる。
async fn assert_connection_count(sim: &ModbusSimulator, expected: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while sim.connection_count() < expected && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sim.connection_count(), expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secret_driver_probe_never_opens_saved_secret_and_reuses_unchanged_session() {
    let app = test_app_with_secret_driver("t12-secret-probe", true).await;
    let sim = ModbusSimulator::start().await;
    let (status, created) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections",
        &app.admin_token,
        json!({"name":"secret-line", "protocol":"secret-test", "settings":{
            "host":"127.0.0.1", "port":sim.addr.port(), "unit_id":1, "word_order":"low_high", "token":"saved-token"
        }}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_i64().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    // There is no session: changing the endpoint must never open the saved token.
    for host in ["127.0.0.1", "localhost"] {
        let (status, body) = admin_write(
            &app.router,
            "POST",
            "/api/plc-connections/test",
            &app.admin_token,
            json!({"protocol":"secret-test", "connectionId":id, "settings":{
                "host":host, "port":listener.local_addr().unwrap().port(), "unit_id":1
            }}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], false, "{body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("settings.token"),
            "{body}"
        );
        assert!(!body.to_string().contains("saved-token"));
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
    }
    assert!(app.secret_inputs.lock().unwrap().is_empty());
    // Explicit inputs still permit a direct probe.
    let settings =
        json!({"host":"127.0.0.1", "port":sim.addr.port(), "unit_id":1, "word_order":"low_high"});
    let mut explicit = settings.clone();
    explicit["token"] = json!("temporary-token");
    let (_, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        json!({"protocol":"secret-test", "connectionId":id, "settings":explicit}),
    )
    .await;
    assert_eq!(body["ok"], true, "{body}");
    assert_connection_count(&sim, 1).await;
    assert_eq!(
        *app.secret_inputs.lock().unwrap(),
        vec![Some("temporary-token".to_owned())],
        "direct probes must receive only the explicitly supplied token"
    );
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("secret-value", group.id, "40001", "u16"))
        .await
        .unwrap();
    app.commit_and_start().await;
    let mut status = app.sessions.status_watch(id).unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        status.wait_for(|s| *s == banto_broker::BrokerConnectionStatus::Connected),
    )
    .await
    .unwrap()
    .unwrap();
    // 直接の接続テストの 1 本 + broker の 1 本。
    assert_connection_count(&sim, 2).await;
    let sockets = sim.connection_count();
    let inputs = app.secret_inputs.lock().unwrap().len();
    // Destroy the sealed row after the broker has connected: reuse needs only the
    // saved reference, never plaintext decryption. The active session is untouched.
    sqlx::query("DELETE FROM plc_connection_secrets WHERE connection_id = ?")
        .bind(id)
        .execute(&app.pool)
        .await
        .unwrap();
    let (_, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        json!({"protocol":"secret-test", "connectionId":id, "settings":settings}),
    )
    .await;
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(sim.connection_count(), sockets, "reuse must not dial again");
    assert_eq!(app.secret_inputs.lock().unwrap().len(), inputs);
    let mut changed = settings;
    changed["port"] = json!(listener.local_addr().unwrap().port());
    let (_, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        json!({"protocol":"secret-test", "connectionId":id, "settings":changed}),
    )
    .await;
    assert_eq!(body["ok"], false, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("保存してから"),
        "{body}"
    );
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn optional_saved_secret_requires_explicit_input_before_direct_probe() {
    let app = test_app_with_secret_driver("t12-optional-secret-probe", true).await;
    let sim = ModbusSimulator::start().await;
    let settings =
        json!({"host":"127.0.0.1", "port":sim.addr.port(), "unit_id":1, "word_order":"low_high"});
    let mut saved_settings = settings.clone();
    saved_settings["token"] = json!("saved-optional-token");
    let (status, created) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections",
        &app.admin_token,
        json!({"name":"optional-secret-line", "protocol":"optional-secret-test", "settings":saved_settings}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_i64().unwrap();

    // Omission must not silently test anonymous access instead of the saved token.
    let (_, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        json!({"protocol":"optional-secret-test", "connectionId":id, "settings":settings}),
    )
    .await;
    assert_eq!(body["ok"], false, "{body}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("保存済みの秘密値はテストに使いません"),
        "{message}"
    );
    assert!(message.contains("null"), "{message}");
    assert!(!body.to_string().contains("saved-optional-token"));
    assert_eq!(sim.connection_count(), 0, "omission must not dial");
    assert!(app.secret_inputs.lock().unwrap().is_empty());

    // Direct probes receive the explicit value, or no token for an explicit no-value choice.
    for value in [json!("temporary-optional-token"), Value::Null, json!("")] {
        let mut explicit = settings.clone();
        explicit["token"] = value;
        let (_, body) = admin_write(
            &app.router,
            "POST",
            "/api/plc-connections/test",
            &app.admin_token,
            json!({"protocol":"optional-secret-test", "connectionId":id, "settings":explicit}),
        )
        .await;
        assert_eq!(body["ok"], true, "{body}");
    }
    assert_connection_count(&sim, 3).await;
    assert_eq!(
        *app.secret_inputs.lock().unwrap(),
        vec![Some("temporary-optional-token".to_owned()), None, None],
        "direct probes must never receive the saved token"
    );

    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("optional-fast", id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("optional-secret-value", group.id, "40001", "u16"))
        .await
        .unwrap();
    app.commit_and_start().await;
    let mut status = app.sessions.status_watch(id).unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        status.wait_for(|s| *s == banto_broker::BrokerConnectionStatus::Connected),
    )
    .await
    .unwrap()
    .unwrap();
    // 直接の接続テストの 3 本 + broker の 1 本。
    assert_connection_count(&sim, 4).await;
    let sockets = sim.connection_count();
    let inputs = app.secret_inputs.lock().unwrap().len();
    sqlx::query("DELETE FROM plc_connection_secrets WHERE connection_id = ?")
        .bind(id)
        .execute(&app.pool)
        .await
        .unwrap();
    let (_, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &app.admin_token,
        json!({"protocol":"optional-secret-test", "connectionId":id, "settings":settings}),
    )
    .await;
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(
        sim.connection_count(),
        sockets,
        "shared reuse must not dial"
    );
    assert_eq!(app.secret_inputs.lock().unwrap().len(), inputs);
    for token in [json!("changed-token"), Value::Null, json!("")] {
        let mut changed = settings.clone();
        changed["token"] = token;
        let (_, body) = admin_write(
            &app.router,
            "POST",
            "/api/plc-connections/test",
            &app.admin_token,
            json!({"protocol":"optional-secret-test", "connectionId":id, "settings":changed}),
        )
        .await;
        assert_eq!(body["ok"], false, "{body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("保存してから"),
            "{body}"
        );
        assert_eq!(
            sim.connection_count(),
            sockets,
            "changed secrets must not dial"
        );
        assert_eq!(app.secret_inputs.lock().unwrap().len(), inputs);
    }
    sim.stop();
}

// ---------------------------------------------------------------------------
// 8. 権限: viewer は 403、CSRF ヘッダ無しは拒否
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn viewer_role_is_forbidden_and_missing_csrf_header_is_rejected() {
    let app = test_app("t12-rbac").await;

    app.users
        .create_user("viewer1", "password123", "閲覧者", Role::Viewer)
        .await
        .expect("create viewer user");
    // `app.auth` is a clone of the same `AuthState` the router was built
    // with (shares the session store), so logging in here produces a token
    // the router actually recognizes - see `TestApp::auth`'s doc comment.
    let viewer_token = app
        .auth
        .login("viewer1", "password123")
        .await
        .expect("viewer login");

    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/plc-connections/test",
        &viewer_token,
        test_payload("modbus-tcp", "127.0.0.1", 1, false),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");

    // Admin token but no CSRF header - rejected by the shared
    // `require_banto_client_header` layer on the whole admin router.
    let status = write_without_csrf_header(
        &app.router,
        "/api/plc-connections/test",
        &app.admin_token,
        test_payload("modbus-tcp", "127.0.0.1", 1, false),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::OK,
        "a request without the X-Banto-Client CSRF header must be rejected"
    );
}

// ---------------------------------------------------------------------------
// R2b-6b（docs/hub/driver/banto-hub-driver-ui-design.md §4.1）: `GET /api/drivers`。実ドライバの
// レジストリ（`common::hub_drivers()` = 組み込み + ホストの接続）で、機器のドライバだけが
// レジストリの順に載り、JSON の形（6c の UI がそのまま読む）が固定されていること。
// ---------------------------------------------------------------------------

/// `GET /api/drivers`。`token` が `None` なら Authorization を付けない。
async fn get_drivers(router: &Router, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = HttpRequest::builder()
        .method("GET")
        .uri("/api/drivers")
        .header(CLIENT_HEADER.0, CLIENT_HEADER.1);
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drivers_list_has_the_device_drivers_in_registry_order_and_no_host_connections() {
    let app = test_app("r2b6b-drivers").await;
    let (status, body) = get_drivers(&app.router, Some(&app.admin_token)).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let ids: Vec<&str> = body
        .as_array()
        .expect("an array")
        .iter()
        .map(|d| d["id"].as_str().unwrap())
        .collect();
    // The registry's order (`DriverRegistry::ids()`); `postgres`・`push`・`virtual`
    // (`HostProvided`) are registered by `hub_drivers()` but not listed.
    // SLMP first (2026-10-24 owner decision), OPC UA last (2026-11-28): `banto_drivers::builtin()`'s order.
    assert_eq!(ids, ["slmp", "modbus-tcp", "opcua"]);
    let registry_ids: Vec<String> = app
        .manager
        .registry()
        .ids()
        .map(|id| id.to_string())
        .collect();
    for host in ["postgres", "push", "virtual"] {
        assert!(
            registry_ids.iter().any(|id| id == host),
            "{host} should be in the registry for this test to mean anything: {registry_ids:?}"
        );
    }

    // The shape, fixed for the generic form (6c).
    let modbus = &body[1];
    let keys: Vec<&str> = modbus
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut keys_sorted = keys.clone();
    keys_sorted.sort_unstable();
    assert_eq!(
        keys_sorted,
        [
            "addressHelp",
            "capabilities",
            "displayName",
            "id",
            "kind",
            "settingsSchema",
            "supportedKinds",
            "transports",
            "vendor",
            "version",
        ]
    );
    assert_eq!(modbus["displayName"], json!("Modbus TCP"));
    assert_eq!(modbus["vendor"], Value::Null);
    assert!(!modbus["version"].as_str().unwrap().is_empty());
    assert_eq!(
        modbus["capabilities"],
        json!({ "read": true, "write": true })
    );
    assert_eq!(modbus["transports"], json!(["tcp"]));
    assert_eq!(modbus["kind"], json!("frame"));
    assert!(!modbus["addressHelp"].as_str().unwrap().is_empty());
    assert_eq!(
        modbus["supportedKinds"],
        json!(["bit", "i16", "u16", "i32", "u32", "f32", "i64", "u64", "f64"])
    );
    let fields = modbus["settingsSchema"]["fields"].as_array().unwrap();
    let field_keys: Vec<&str> = fields.iter().map(|f| f["key"].as_str().unwrap()).collect();
    assert_eq!(field_keys, ["host", "port", "unit_id", "word_order"]);
    assert_eq!(
        fields[0],
        json!({
            "key": "host", "label": "ホスト", "help": null, "kind": { "type": "host" },
            "required": true, "default": null, "group": "basic",
        })
    );
    assert_eq!(
        fields[1],
        json!({
            "key": "port", "label": "ポート", "help": null,
            "kind": { "type": "integer", "min": 1, "max": 65535 },
            "required": true, "default": 502, "group": "basic",
        })
    );
    assert_eq!(fields[3]["kind"]["type"], json!("choice"));
    assert_eq!(
        fields[3]["kind"]["options"][0],
        json!({ "value": "low_high", "label": "low_high（MELSEC標準）" })
    );
    assert_eq!(fields[3]["default"], json!("high_low"));
    assert_eq!(fields[3]["group"], json!("advanced"));

    let slmp = &body[0];
    assert_eq!(slmp["kind"], json!("frame"));
    // #1501 段 ②-a: f64 is listed for labels (LREAL); a device refuses it in parse_address.
    assert_eq!(
        slmp["supportedKinds"],
        json!(["bit", "i16", "u16", "i32", "u32", "f32", "f64", "string"])
    );
    let slmp_keys: Vec<&str> = slmp["settingsSchema"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        slmp_keys,
        [
            "host",
            "port",
            "cpu_type",
            "word_order",
            "clock_method",
            "clock_set_words",
            "clock_request_bit",
            "clock_done_bit",
            "clock_error_bit",
            "clock_read_words",
            "clock_timeout_ms"
        ]
    );
    assert_eq!(slmp["settingsSchema"]["fields"][1]["default"], json!(5007));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drivers_list_needs_a_session_and_a_viewer_may_read_it() {
    let app = test_app("r2b6b-drivers-auth").await;
    let (status, _) = get_drivers(&app.router, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = get_drivers(&app.router, Some("not-a-token")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    app.users
        .create_user("viewer-d", "password123", "閲覧者", Role::Viewer)
        .await
        .expect("create viewer user");
    let viewer_token = app
        .auth
        .login("viewer-d", "password123")
        .await
        .expect("viewer login");
    let (status, body) = get_drivers(&app.router, Some(&viewer_token)).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.as_array().map(Vec::len), Some(3), "{body:?}");
}

#[cfg(feature = "wasm-test-fixtures")]
#[path = "t12_device_address/mod.rs"]
mod device_address_test;

#[cfg(feature = "wasm-test-fixtures")]
#[path = "t12_modbus_wasm_join/mod.rs"]
mod modbus_wasm_join_test;

#[cfg(feature = "wasm-test-fixtures")]
#[path = "t12_wasm_all_simulation/mod.rs"]
mod wasm_all_simulation_test;

#[cfg(feature = "wasm-test-fixtures")]
#[path = "t12_slmp_wasm/mod.rs"]
mod slmp_wasm_test;

#[cfg(feature = "wasm-test-fixtures")]
#[path = "t12_slmp_wasm_write/mod.rs"]
mod slmp_wasm_write_test;

#[cfg(feature = "wasm-test-fixtures")]
#[path = "t12_slmp_wasm_q_write/mod.rs"]
mod slmp_wasm_q_write_test;

#[cfg(feature = "wasm-test-fixtures")]
#[path = "t12_slmp_wasm_operational_write/mod.rs"]
mod slmp_wasm_operational_write_test;

#[cfg(feature = "wasm-test-fixtures")]
#[path = "t12_slmp_wasm_clock/mod.rs"]
mod slmp_wasm_clock_test;

#[cfg(feature = "wasm-test-fixtures")]
#[path = "t12_slmp_wasm_hub_live/mod.rs"]
mod slmp_wasm_hub_live_test;

#[cfg(feature = "wasm-test-fixtures")]
#[path = "t12_wasm_live_917/mod.rs"]
mod wasm_live_917_test;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_slmp_v_is_rejected_by_tag_rest_and_csv_style_batch() {
    let app = test_app("slmp-v-registration").await;
    let conn =
        PlcConnectionService::with_registry(app.pool.clone(), app.manager.registry().clone())
            .create(slmp_conn_input("v-line", 5007))
            .await
            .unwrap();
    let group =
        CollectionGroupService::with_registry(app.pool.clone(), app.manager.registry().clone())
            .create(group_input("line", conn.id, 60_000))
            .await
            .unwrap();
    let payload = |name: &str, address: &str| {
        json!({
            "name": name, "collectionGroupId": group.id, "address": address,
            "dataType": "bit", "enabled": true, "writable": false
        })
    };
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/tags",
        &app.admin_token,
        payload("v-single", "V1"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    assert_eq!(body["field_errors"][0]["field"], "address", "{body:?}");
    assert!(body.to_string().contains("定期収集"), "{body:?}");
    // CSV import submits its parsed rows to the batch endpoint.
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/tags/batch",
        &app.admin_token,
        json!({"tags": [payload("csv-ok", "M1"), payload("csv-v", "V1")], "dryRun": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["ok"], false, "{body:?}");
    assert_eq!(body["count"], 0, "{body:?}");
    assert_eq!(body["errors"][0]["index"], 1, "{body:?}");
    assert_eq!(
        body["errors"][0]["fieldErrors"][0]["field"], "address",
        "{body:?}"
    );
    assert!(body.to_string().contains("定期収集"), "{body:?}");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tags WHERE collection_group_id = ?")
        .bind(group.id)
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let (status, body) = admin_write(
        &app.router,
        "POST",
        "/api/tags",
        &app.admin_token,
        payload("m-accepted", "M1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["address"], "M1", "{body:?}");
}

#[path = "t12_group_write_timing/mod.rs"]
mod group_write_timing_test;
