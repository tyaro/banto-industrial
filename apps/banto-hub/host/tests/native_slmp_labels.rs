//! ネイティブ SLMP のラベル読出し（041C、`@名前`）の hub を通した一巡（#1501 段 ②-c、
//! docs/hub/driver/native-slmp-label-design.md §6「hub の一巡」・§9）。
//!
//! 相手は `Simulator`（041C に答える模擬 PLC。R08 の実測 §9 のバイト列を置く）。製品の UI と同じ
//! REST（`/api/plc-connections`・`/api/collection-groups`・`/api/tags`）で登録し、周期収集の値
//! （`GET /api/v1/values/{tag}`）と read-now を確かめる。`TestApp` などの足場は、各 `tests/*.rs` が
//! 独立したクレートで private helper を共有できないため `t20_read_now.rs` から複製している。
//! 文字列タグは収集のキャッシュに載らない（S1）ので、文字列は read-now で確かめる。

use banto_hub_core::db::Db;
use banto_hub_core::rest::user_session_lookup;
use banto_server::SessionValidation;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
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
use banto_hub_core::rest::api_router;
use banto_hub_core::settings::SettingsService;
use banto_hub_core::users::UsersService;
use banto_hub_core::write_audit::WriteAuditService;
use banto_hub_core::write_control::WriteControl;
use banto_hub_core::write_rate::{WriteRateLimitConfig, WriteRateLimiter};
use banto_plc::slmp::address::SlmpDevice;
use banto_plc_write::slmp::simulator::Simulator;
use banto_server::{AuthState, Identity};
use banto_tags::{CollectionGroupService, PlcConnectionService, TagService};
use banto_tstore::SystemClock;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use std::sync::Mutex;
use tokio::sync::broadcast;
use tower::ServiceExt;

mod common;
use common::TempEnv;

const TEMP_ENV_PREFIX: &str = "banto-hub-native-slmp-labels-it";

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

/// Poll `predicate` every 20ms until it returns true or `timeout` elapses.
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

struct TestApp {
    router: Router,
    admin_token: String,
    pool: SqlitePool,
    manager: Arc<CollectorManager>,
    /// T15-4/T12 と同じ non-spawning peek を直接操作する(`stop_and_join`で
    /// セッション無し状態を作る)ためのハンドル - `tests/t15_write_peek.rs`
    /// と同じ理由。
    sessions: Arc<HubSessions>,
    /// 製品と同じ入口で収集を起こす（router には渡さない - これらの試験は
    /// わざとコントローラのゲートの無い router を使う）。
    controller: Arc<CollectionController>,
    _env: TempEnv,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        common::shutdown_test_app(&self.manager, &self.pool);
    }
}

impl TestApp {
    /// 登録の後に catalog を commit して、通常運転（`Configured`）で収集を
    /// 起こす（製品の「設定を保存 → 収集開始」と同じ順。収集中なら live apply）。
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
    let admin_token = auth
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
    let rate_limiter = Arc::new(tokio::sync::Mutex::new(WriteRateLimiter::new(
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

    // 製品の入口と同じく、ドライバのレジストリつきのサービス（ドライバの `parse_address` を通る）。
    let registry = sessions.drivers().registry.clone();
    let router = api_router(
        users,
        audit,
        PlcConnectionService::with_registry(pool.clone(), registry.clone()),
        CollectionGroupService::with_registry(pool.clone(), registry.clone()),
        TagService::with_registry(pool.clone(), registry),
        api_keys,
        manager.clone(),
        auth,
        local_admin,
        events_tx,
        write_control.clone(),
        write_audit,
        mqtt,
        grpc_server,
        rate_limiter,
        banto_hub_core::profile_paths::DEFAULT_PROFILE_ID.to_string(),
    );

    let controller = Arc::new(CollectionController::new(manager.clone()));
    TestApp {
        router,
        admin_token,
        pool,
        manager,
        sessions,
        controller,
        _env: env,
    }
}

async fn get_json(router: &Router, path: &str, bearer: &str) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::get(path)
                .header("Authorization", format!("Bearer {bearer}"))
                .body(Body::empty())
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

async fn admin_post(router: &Router, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::post(path)
                .header("Authorization", format!("Bearer {token}"))
                .header("X-Banto-Client", "banto")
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

async fn issue_key(router: &Router, admin_token: &str, name: &str, scopes: &[&str]) -> String {
    let (status, body) = admin_post(
        router,
        "/api/api-keys",
        admin_token,
        json!({ "name": name, "scopes": scopes }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    body["key"].as_str().unwrap().to_string()
}

/// JSON の数値は整数・小数の別を問わず値で比べる（キャッシュ読みは `7.0` で返る）。
fn same_value(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// 登録（REST）の POST。
async fn rest_post(app: &TestApp, path: &str, body: Value) -> (StatusCode, Value) {
    admin_post(&app.router, path, &app.admin_token, body).await
}

/// 模擬 PLC に R08 の実測（§9）のラベルと D100 = 7 を置く。
fn seed_r08(sim: &Simulator) {
    sim.set_label("BANTO_ARR[0].vInt", 4, &[0x2e, 0xfb]);
    sim.set_label("BANTO_ARR[1].vDint", 5, &[0xc0, 0x1d, 0xfe, 0xff]);
    sim.set_label("BANTO_ARR[2].vUdint", 3, &[0x00, 0x5e, 0xd0, 0xb2]);
    sim.set_label("BANTO_ARR[3].vReal", 6, &[0x00, 0x00, 0xc0, 0x3f]);
    sim.set_label("BANTO_ARR[0].vLreal", 7, &2.25f64.to_le_bytes());
    sim.set_label("BANTO_ARR[0].vBit", 1, &[0x01, 0x00]);
    let mut text = b"ABC".to_vec();
    text.resize(12, 0);
    sim.set_label("BANTO_ARR[0].vStr", 9, &text);
    sim.set_label("BANTO_ARR[0].番号", 2, &[0x34, 0x12]);
    sim.set_word(SlmpDevice::D, 100, 7);
}

struct Scene {
    app: TestApp,
    sim: Simulator,
    group_id: i64,
    /// `read:line1.fast.*` の API キー。
    key: String,
}

impl Scene {
    /// REST で接続（`cpu_type`）とグループ（100ms）を作る。収集はまだ始めない。
    async fn new(label: &str, cpu_type: &str) -> Scene {
        let app = test_app(label).await;
        let sim = Simulator::start().await;
        let (status, conn) = rest_post(
            &app,
            "/api/plc-connections",
            json!({
                "name": "line1", "protocol": "slmp", "enabled": true, "simulation": false,
                "settings": {
                    "host": "127.0.0.1", "port": sim.addr.port(), "cpu_type": cpu_type,
                    "word_order": "low_high",
                },
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{conn:?}");
        let (status, group) = rest_post(
            &app,
            "/api/collection-groups",
            json!({ "name": "fast", "plcConnectionId": conn["id"], "periodMs": 100 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{group:?}");
        let key = issue_key(
            &app.router,
            &app.admin_token,
            "reader",
            &["read:line1.fast.*"],
        )
        .await;
        Scene {
            group_id: group["id"].as_i64().unwrap(),
            app,
            sim,
            key,
        }
    }

    /// REST でタグを 1 本登録する。応答をそのまま返す（保存の拒否を確かめる場面がある）。
    async fn add(
        &self,
        name: &str,
        address: &str,
        data_type: &str,
        string_length: Option<i64>,
    ) -> (StatusCode, Value) {
        let mut body = json!({
            "name": name, "collectionGroupId": self.group_id,
            "address": address, "dataType": data_type, "enabled": true,
        });
        if let Some(words) = string_length {
            body["stringLength"] = words.into();
        }
        rest_post(&self.app, "/api/tags", body).await
    }

    async fn add_ok(&self, name: &str, address: &str, data_type: &str) {
        let (status, body) = self.add(name, address, data_type, None).await;
        assert_eq!(status, StatusCode::OK, "{name} {address}: {body:?}");
    }

    async fn start(&self) {
        self.app.commit_and_start().await;
    }

    /// 周期収集の値（キャッシュ読み）。
    async fn cached(&self, tag: &str) -> Value {
        let (status, body) = get_json(
            &self.app.router,
            &format!("/api/v1/values/line1.fast.{tag}"),
            &self.key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{tag}: {body:?}");
        body
    }

    /// `tag` が Good になり値が `expected` と一致するまで待つ。
    async fn expect_good(&self, tag: &str, expected: Value) {
        let last = std::cell::RefCell::new(Value::Null);
        let ok = wait_until(Duration::from_secs(10), || async {
            let now = self.cached(tag).await;
            let hit = now["q"] == "good" && same_value(&now["v"], &expected);
            *last.borrow_mut() = now;
            hit
        })
        .await;
        let (_, status) = get_json(&self.app.router, "/api/v1/status", &self.key).await;
        assert!(
            ok,
            "{tag}: expected good {expected}, last {:?}\nstatus {status:?}\nreads {} label reads {}",
            last.borrow(),
            self.sim.read_command_count(),
            self.sim.label_read_count()
        );
    }

    /// `tag` が Good でないこと（いま見えている値で）。
    async fn expect_not_good(&self, tag: &str) {
        let body = self.cached(tag).await;
        assert_ne!(body["q"], "good", "{tag}: {body:?}");
    }

    async fn read_now(&self, tag: &str) -> (StatusCode, Value) {
        get_json(
            &self.app.router,
            &format!("/api/v1/values/line1.fast.{tag}/read-now"),
            &self.key,
        )
        .await
    }

    /// 周期収集が少なくとも `n` 回、041C を送るまで待つ。
    async fn wait_label_reads(&self, n: usize) {
        let ok = wait_until(Duration::from_secs(10), || async {
            self.sim.label_read_count() >= n
        })
        .await;
        assert!(
            ok,
            "041C が {n} 回届かない（{}）",
            self.sim.label_read_count()
        );
    }

    fn finish(self) {
        self.sim.stop();
    }
}

/// R08 の実測のバイト列を置いた模擬 PLC を相手に、全型のラベル（と D100）が周期収集で Good、
/// read-now でも同じ値になる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn label_tags_read_good_through_periodic_collection_and_read_now() {
    let scene = Scene::new("labels-good", "R").await;
    seed_r08(&scene.sim);
    let labels = [
        ("vint", "@BANTO_ARR[0].vInt", "i16", json!(-1234)),
        ("vdint", "@BANTO_ARR[1].vDint", "i32", json!(-123456)),
        (
            "vudint",
            "@BANTO_ARR[2].vUdint",
            "u32",
            json!(3_000_000_000u32),
        ),
        ("vreal", "@BANTO_ARR[3].vReal", "f32", json!(1.5)),
        ("vlreal", "@BANTO_ARR[0].vLreal", "f64", json!(2.25)),
        ("vbit", "@BANTO_ARR[0].vBit", "bit", json!(1)),
        ("number", "@BANTO_ARR[0].番号", "u16", json!(4660)),
    ];
    for (name, address, data_type, _) in &labels {
        scene.add_ok(name, address, data_type).await;
    }
    let (status, body) = scene
        .add("vstr", "@BANTO_ARR[0].vStr", "string", Some(6))
        .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    scene.add_ok("d100", "D100", "u16").await;
    scene.start().await;

    for (name, _, _, expected) in &labels {
        scene.expect_good(name, expected.clone()).await;
    }
    scene.expect_good("d100", json!(7)).await;
    assert!(scene.sim.label_read_count() >= 1);
    assert!(scene.sim.read_command_count() >= 1);

    // read-now（収集のキャッシュを通らない経路）。文字列はこの経路でしか読めない。
    let (status, body) = scene.read_now("vint").await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(same_value(&body["v"], &json!(-1234)), "{body:?}");
    assert_eq!(body["q"], "good");
    let (status, body) = scene.read_now("vstr").await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["v"], "ABC", "{body:?}");
    scene.finish();
}

/// 型の合わないラベル（LREAL を u16 で）は Bad になり、同じ接続の他のタグは Good のまま。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_label_with_the_wrong_data_type_is_bad_while_the_others_stay_good() {
    let scene = Scene::new("labels-mismatch", "R").await;
    seed_r08(&scene.sim);
    scene.add_ok("vint", "@BANTO_ARR[0].vInt", "i16").await;
    scene.add_ok("wrong", "@BANTO_ARR[0].vLreal", "u16").await;
    scene.add_ok("d100", "D100", "u16").await;
    scene.start().await;

    scene.expect_good("vint", json!(-1234)).await;
    scene.expect_good("d100", json!(7)).await;
    scene.expect_not_good("wrong").await;
    // 接続は保たれ、他のタグは更新され続ける（041C が周期ごとに届き、Good のまま）。
    let before = scene.sim.label_read_count();
    scene.wait_label_reads(before + 2).await;
    scene.expect_good("vint", json!(-1234)).await;
    scene.expect_good("d100", json!(7)).await;
    scene.expect_not_good("wrong").await;
    assert_eq!(scene.app.sessions.connection_count(), 1);
    scene.finish();
}

/// 存在しないラベルが同じ 041C に混じると PLC は要求全体を 0x4030 で断る。その 041C のラベルは
/// 全部 Bad になるが、デバイスのタグは Good のままで、接続も保たれる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_label_makes_its_whole_041c_bad_but_not_the_device_tags() {
    let scene = Scene::new("labels-missing", "R").await;
    seed_r08(&scene.sim);
    scene.add_ok("vint", "@BANTO_ARR[0].vInt", "i16").await;
    scene.add_ok("ghost", "@NO_SUCH_LABEL", "u16").await;
    scene.add_ok("d100", "D100", "u16").await;
    scene.start().await;

    scene.expect_good("d100", json!(7)).await;
    scene.wait_label_reads(2).await;
    scene.expect_not_good("vint").await;
    scene.expect_not_good("ghost").await;
    // read-now は 1 タグだけの 041C なので、存在するラベルは読め、存在しない名前は 0x40C0 で断られ、
    // その失敗の文言は終了コードの意味（ラベル）を伝える。
    let (status, body) = scene.read_now("vint").await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let (status, body) = scene.read_now("ghost").await;
    assert_ne!(status, StatusCode::OK, "{body:?}");
    assert!(body.to_string().contains("ラベル"), "{body:?}");
    assert_eq!(scene.app.sessions.connection_count(), 1);
    scene.expect_good("d100", json!(7)).await;
    scene.finish();
}

/// 保存の経路: f64 はラベルなら保存でき、デバイスのアドレスでは「ラベル（@名前）だけ」と断られる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saving_f64_is_allowed_on_a_label_and_refused_on_a_device() {
    let scene = Scene::new("labels-save-f64", "R").await;
    let (status, body) = scene
        .add("lreal", "@BANTO_ARR[0].vLreal", "f64", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let (status, body) = scene.add("dev", "D200", "f64", None).await;
    assert_ne!(status, StatusCode::OK, "{body:?}");
    assert!(
        body.to_string().contains("ラベル（@名前）だけ"),
        "address error should say f64 is for labels only: {body:?}"
    );
    scene.finish();
}

/// Q の接続: ラベルのタグは保存できるが Good にならず、041C は 1 つも送らない。デバイスは読める。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_q_connection_never_sends_041c_and_the_label_tag_is_never_good() {
    let scene = Scene::new("labels-q", "Q").await;
    seed_r08(&scene.sim);
    scene.add_ok("vint", "@BANTO_ARR[0].vInt", "i16").await;
    scene.add_ok("d100", "D100", "u16").await;
    scene.start().await;

    scene.expect_good("d100", json!(7)).await;
    // 何周か回しても Good にならず、041C は届かない。
    let reads = scene.sim.read_command_count();
    let ok = wait_until(Duration::from_secs(10), || async {
        scene.sim.read_command_count() >= reads + 3
    })
    .await;
    assert!(ok, "device reads should keep going");
    scene.expect_not_good("vint").await;
    assert_eq!(scene.sim.label_read_count(), 0);
    let (status, body) = scene.read_now("vint").await;
    assert_ne!(status, StatusCode::OK, "{body:?}");
    assert!(body.to_string().contains("iQ-R"), "{body:?}");
    assert_eq!(scene.sim.label_read_count(), 0);
    scene.finish();
}

// ---------------------------------------------------------------------------
// gx3sim（#1501 段 ②-c、gx3-scan-monitor#23）。時計の試験（native_slmp_clock.rs）と同じ形。
// `Gx3sim` はその複製（共有には tests のクレート分割か common への移動が要るため、小さい
// 補助は複製した）。`--slmp-write` は要らないので渡さない。
// ---------------------------------------------------------------------------

/// gx3sim の子プロセス。Drop で必ず kill・wait する。出力の行は別スレッドが `lines` に貯める。
struct Gx3sim {
    child: std::process::Child,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Drop for Gx3sim {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Gx3sim {
    /// `gx3sim --monitor <sample> --slmp <port>` を起動し、stdout・stderr を行ごとに読むスレッドを立てる。
    fn spawn(exe: &str, sample: &str, port: u16) -> Self {
        use std::io::BufRead;
        let mut child = std::process::Command::new(exe)
            .arg("--monitor")
            .arg(sample)
            .args(["--slmp", &port.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn gx3sim");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let out = child.stdout.take().expect("stdout");
        let err = child.stderr.take().expect("stderr");
        for stream in [
            Box::new(out) as Box<dyn std::io::Read + Send>,
            Box::new(err) as Box<dyn std::io::Read + Send>,
        ] {
            let lines = lines.clone();
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stream);
                let mut buf = Vec::new();
                while reader.read_until(b'\n', &mut buf).unwrap_or(0) > 0 {
                    let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                    lines.lock().unwrap().push(line);
                    buf.clear();
                }
            });
        }
        Self { child, lines }
    }

    fn tail(&self) -> String {
        let lines = self.lines.lock().unwrap();
        let from = lines.len().saturating_sub(10);
        lines[from..].join("\n")
    }

    fn ensure_alive(&mut self) -> Result<(), String> {
        match self.child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => Err(format!(
                "gx3sim exited ({status}); output tail:\n{}",
                self.tail()
            )),
            Err(err) => Err(format!("try_wait failed: {err}")),
        }
    }

    /// `待受開始` と `:<port>` を含む行が出るまで待つ（上限 15 秒）。TCP には触れない。
    async fn wait_listening(&mut self, port: u16) -> Result<(), String> {
        let needle = format!(":{port}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let seen = self.lines.lock().unwrap().iter().any(|l| {
                l.contains("待受開始")
                    && l.match_indices(&needle).any(|(i, _)| {
                        !l[i + needle.len()..]
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_ascii_digit())
                    })
            });
            if seen {
                return Ok(());
            }
            self.ensure_alive()?;
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "gx3sim did not report listening on :{port}; output tail:\n{}",
                    self.tail()
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// gx3sim（`samples/structure-array-members.gx3`）を相手に、`@STORE[0].ID` が Good になり、
/// 存在しない名前は Bad になる。試験が自分で `127.0.0.1` に gx3sim を起動する（外から向け先は渡せない）。
/// `BANTO_GX3SIM_EXE`・`BANTO_GX3SIM_LABEL_SAMPLE` のどちらかが無ければ何もしない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs gx3sim; set BANTO_GX3SIM_EXE and BANTO_GX3SIM_LABEL_SAMPLE"]
async fn labels_against_gx3sim_read_good_and_a_missing_name_is_bad() {
    let (Ok(exe), Ok(sample)) = (
        std::env::var("BANTO_GX3SIM_EXE"),
        std::env::var("BANTO_GX3SIM_LABEL_SAMPLE"),
    ) else {
        return;
    };
    let host = "127.0.0.1";
    let port = {
        let l = std::net::TcpListener::bind((host, 0)).expect("free port");
        l.local_addr().expect("addr").port()
    };
    let mut gx3sim = Gx3sim::spawn(&exe, &sample, port);
    if let Err(msg) = gx3sim.wait_listening(port).await {
        panic!("{msg}");
    }
    gx3sim.ensure_alive().expect("gx3sim alive");

    // 存在しない名前が同じ 041C に混ざると全部 Bad になるので、別々の接続（同じ gx3sim へ 2 本）で確かめる。
    let app = test_app("labels-gx3sim").await;
    let mut keys = Vec::new();
    for (conn_name, tag_name, address) in [
        ("line1", "store_id", "@STORE[0].ID"),
        ("line2", "ghost", "@NO_SUCH_LABEL"),
    ] {
        let (status, conn) = rest_post(
            &app,
            "/api/plc-connections",
            json!({
                "name": conn_name, "protocol": "slmp", "enabled": true, "simulation": false,
                "settings": {
                    "host": host, "port": port, "cpu_type": "R", "word_order": "low_high",
                },
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{conn:?}");
        let (status, group) = rest_post(
            &app,
            "/api/collection-groups",
            json!({ "name": "fast", "plcConnectionId": conn["id"], "periodMs": 100 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{group:?}");
        let (status, body) = rest_post(
            &app,
            "/api/tags",
            json!({
                "name": tag_name, "collectionGroupId": group["id"],
                "address": address, "dataType": "u16", "enabled": true,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        let scope = format!("read:{conn_name}.fast.*");
        keys.push((
            format!("/api/v1/values/{conn_name}.fast.{tag_name}"),
            issue_key(&app.router, &app.admin_token, conn_name, &[scope.as_str()]).await,
        ));
    }
    app.commit_and_start().await;

    let (good_path, good_key) = &keys[0];
    let last = std::cell::RefCell::new(Value::Null);
    let ok = wait_until(Duration::from_secs(10), || async {
        let now = get_json(&app.router, good_path, good_key).await.1;
        let hit = now["q"] == "good";
        *last.borrow_mut() = now;
        hit
    })
    .await;
    let last = last.into_inner();
    assert!(ok, "@STORE[0].ID should become good: {last:?}");
    assert!(last["v"].is_number(), "{last:?}");

    // 存在しない名前は（gx3sim が 0x40C0 を返し）Good にならない。Good の方が出た後なので、
    // もう何周か読まれている。
    let (bad_path, bad_key) = &keys[1];
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (status, body) = get_json(&app.router, bad_path, bad_key).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_ne!(body["q"], "good", "{body:?}");
    gx3sim.ensure_alive().expect("gx3sim alive at the end");
}
