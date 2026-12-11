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

/// `Scene` を使わない場面（外から起動した gx3sim が相手）でも同じ手動書き込みを使うための本体。
async fn admin_write_via(app: &TestApp, tag_id: i64, v: Value) -> (StatusCode, Value) {
    let response = app
        .router
        .clone()
        .oneshot(
            HttpRequest::get(format!("/api/tags/{tag_id}/write-target"))
                .header("Authorization", format!("Bearer {}", app.admin_token))
                .header("X-Banto-Client", "banto")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let view: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::OK, "{view:?}");
    let Some(target) = view["target"].as_str() else {
        return (StatusCode::CONFLICT, view);
    };
    rest_post(
        app,
        &format!("/api/tags/{tag_id}/write"),
        json!({ "v": v, "expectedTarget": target }),
    )
    .await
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

    /// `writable: true` でタグを登録し、タグの ID を返す（#1501 段 ③-b）。
    async fn add_writable(
        &self,
        name: &str,
        address: &str,
        data_type: &str,
        string_length: Option<i64>,
    ) -> i64 {
        let mut body = json!({
            "name": name, "collectionGroupId": self.group_id,
            "address": address, "dataType": data_type, "enabled": true, "writable": true,
        });
        if let Some(words) = string_length {
            body["stringLength"] = words.into();
        }
        let (status, body) = rest_post(&self.app, "/api/tags", body).await;
        assert_eq!(status, StatusCode::OK, "{name} {address}: {body:?}");
        body["id"].as_i64().expect("tag id")
    }

    /// 書き込みの受付を入れる（管理画面の「書き込みを許可」と同じ）。
    async fn enable_writes(&self) {
        let (status, body) = rest_post(&self.app, "/api/write-control/enable", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
    }

    /// 管理画面の手動書き込み（`GET .../write-target` → `POST .../write`）。`(状態, 本文)` を返す。
    /// 書き込み先の照合（`expectedTarget`）が取れない（`write-target` が書けないと言う）ときは
    /// その応答をそのまま返す。
    async fn admin_write(&self, tag_id: i64, v: Value) -> (StatusCode, Value) {
        admin_write_via(&self.app, tag_id, v).await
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
// ラベルの書込み（141B、#1501 段 ③-b）。管理画面の手動書き込み（1 要求 1 タグ）で書くので、
// デバイスとラベルを 1 つのバッチに混ぜる場面（③-a の単体の試験が持つ）はここでは作れない。
// ---------------------------------------------------------------------------

/// i16 のラベルを書く: 模擬 PLC に `d2 04`（型 ID は保たれる）が入り、read-now が書いた値を返す。
/// 141B は 1 回だけ。041C（型の確認）が 141B より前に届く順は、ドライバの単体の試験
/// （`a_label_write_checks_every_type_then_writes_one_141b`）の役目: 周期の収集も 041C を送るので、
/// ハブの一巡では書込みの前の 041C と見分けられない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writing_an_i16_label_puts_its_bytes_and_reads_back() {
    let scene = Scene::new("labels-write-i16", "R").await;
    seed_r08(&scene.sim);
    let id = scene
        .add_writable("vint", "@BANTO_ARR[0].vInt", "i16", None)
        .await;
    scene.start().await;
    scene.enable_writes().await;

    let (status, body) = scene.admin_write(id, json!(1234)).await;
    assert!(status.is_success(), "{status} {body:?}");
    assert_eq!(body["result"], "ok", "{body:?}");
    assert_eq!(scene.sim.label_write_count(), 1);
    assert_eq!(
        scene.sim.get_label("BANTO_ARR[0].vInt"),
        Some((4, vec![0xd2, 0x04]))
    );
    let (status, body) = scene.read_now("vint").await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(same_value(&body["v"], &json!(1234)), "{body:?}");
    scene.finish();
}

/// f64 と STRING(6 語) のラベルを書く。STRING は「XY」+ NUL + 0 埋めで 12 バイト。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writing_f64_and_string_labels_puts_the_right_bytes() {
    let scene = Scene::new("labels-write-f64-str", "R").await;
    seed_r08(&scene.sim);
    let lreal = scene
        .add_writable("lreal", "@BANTO_ARR[0].vLreal", "f64", None)
        .await;
    let vstr = scene
        .add_writable("vstr", "@BANTO_ARR[0].vStr", "string", Some(6))
        .await;
    scene.start().await;
    scene.enable_writes().await;

    let (status, body) = scene.admin_write(lreal, json!(2.5)).await;
    assert!(status.is_success(), "{status} {body:?}");
    assert_eq!(
        scene.sim.get_label("BANTO_ARR[0].vLreal"),
        Some((7, 2.5f64.to_le_bytes().to_vec()))
    );
    let (status, body) = scene.admin_write(vstr, json!("XY")).await;
    assert!(status.is_success(), "{status} {body:?}");
    let mut expected = b"XY".to_vec();
    expected.resize(12, 0);
    assert_eq!(
        scene.sim.get_label("BANTO_ARR[0].vStr"),
        Some((9, expected))
    );
    assert_eq!(scene.sim.label_write_count(), 2);
    scene.finish();
}

/// 型の合わないタグ（LREAL のラベルを u16 で登録）は書込みが失敗し、141B は 1 つも送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_type_mismatch_fails_the_write_and_sends_no_141b() {
    let scene = Scene::new("labels-write-mismatch", "R").await;
    seed_r08(&scene.sim);
    let id = scene
        .add_writable("wrong", "@BANTO_ARR[0].vLreal", "u16", None)
        .await;
    scene.start().await;
    scene.enable_writes().await;

    let (status, body) = scene.admin_write(id, json!(5)).await;
    assert!(!status.is_success(), "{status} {body:?}");
    assert!(body.to_string().contains('型'), "{status} {body:?}");
    assert_eq!(scene.sim.label_write_count(), 0);
    assert_eq!(
        scene.sim.get_label("BANTO_ARR[0].vLreal"),
        Some((7, 2.25f64.to_le_bytes().to_vec()))
    );
    scene.finish();
}

/// 存在しないラベルへの書込みは失敗し（「ラベル」の文言）、何も書かない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writing_a_missing_label_fails_with_a_label_message_and_writes_nothing() {
    let scene = Scene::new("labels-write-missing", "R").await;
    seed_r08(&scene.sim);
    let id = scene
        .add_writable("ghost", "@NO_SUCH_LABEL", "u16", None)
        .await;
    scene.start().await;
    scene.enable_writes().await;

    let (status, body) = scene.admin_write(id, json!(5)).await;
    assert!(!status.is_success(), "{status} {body:?}");
    assert!(body.to_string().contains("ラベル"), "{status} {body:?}");
    assert_eq!(scene.sim.label_write_count(), 0);
    scene.finish();
}

/// `writable` で登録していないラベルのタグは、ハブが書込みを断る（PLC へは何も送らない）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_label_tag_saved_without_writable_is_refused_by_the_hub() {
    let scene = Scene::new("labels-write-readonly", "R").await;
    seed_r08(&scene.sim);
    let (status, body) = scene.add("ro", "@BANTO_ARR[0].vInt", "i16", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let id = body["id"].as_i64().expect("tag id");
    scene.start().await;
    scene.enable_writes().await;

    let (status, body) = scene.admin_write(id, json!(5)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body["error"], "not_writable", "{body:?}");
    assert_eq!(scene.sim.label_write_count(), 0);
    scene.finish();
}

/// Q の接続: ラベルの書込みは「iQ-R」の文言で失敗し、041C も 141B も送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_q_connection_label_write_fails_mentioning_iqr_and_sends_nothing() {
    let scene = Scene::new("labels-write-q", "Q").await;
    seed_r08(&scene.sim);
    let id = scene
        .add_writable("vint", "@BANTO_ARR[0].vInt", "i16", None)
        .await;
    scene.start().await;
    scene.enable_writes().await;

    let (status, body) = scene.admin_write(id, json!(5)).await;
    assert!(!status.is_success(), "{status} {body:?}");
    assert!(body.to_string().contains("iQ-R"), "{status} {body:?}");
    assert_eq!(scene.sim.label_read_count(), 0);
    assert_eq!(scene.sim.label_write_count(), 0);
    scene.finish();
}

/// #1503: 128 本の u16（`ZR11888`〜`ZR12015`、writable）を 1 回の `POST /api/v1/values/batch` で
/// 書くと、ネイティブ SLMP は隣り合う 128 語を 1 回の 1401 にまとめる（模擬 PLC の書込みコマンド
/// が +1）。書込み可でない `ZR12016` は hub が断り、何も送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_128_word_zr_row_goes_in_one_1401_through_the_batch_and_a_non_writable_tag_is_refused() {
    let scene = Scene::new("zr-row-batch", "R").await;
    let mut writes = Vec::new();
    for i in 0..128u32 {
        let name = format!("z{i}");
        scene
            .add_writable(&name, &format!("ZR{}", 11888 + i), "u16", None)
            .await;
        writes.push(json!({ "tag": format!("line1.fast.{name}"), "v": 1000 + i }));
    }
    scene.add_ok("zro", "ZR12016", "u16").await;
    scene.start().await;
    scene.enable_writes().await;
    // write スコープにワイルドカードは使えないので、タグを 1 本ずつ列挙する。
    let mut scopes: Vec<String> = (0..128).map(|i| format!("write:line1.fast.z{i}")).collect();
    scopes.push("write:line1.fast.zro".to_string());
    let scopes: Vec<&str> = scopes.iter().map(String::as_str).collect();
    let writer = issue_key(&scene.app.router, &scene.app.admin_token, "writer", &scopes).await;

    // 書込み可でないタグ: hub が断り、PLC へは何も送らない。
    let before = scene.sim.write_command_count();
    let (status, body) = admin_post(
        &scene.app.router,
        "/api/v1/values/batch",
        &writer,
        json!({ "writes": [{ "tag": "line1.fast.zro", "v": 5 }] }),
    )
    .await;
    // 断った理由まで見る: 名前の誤りなど別の検査で落ちても通ってしまわないよう、
    // 応答の項目が `not_writable` であることを確かめる（#1503 のレビュー）。
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let refused = &body["writes"][0];
    assert_eq!(refused["ok"], false, "{body:?}");
    assert_eq!(refused["error"], "not_writable", "{body:?}");
    assert_eq!(scene.sim.write_command_count(), before, "{body:?}");
    assert_eq!(scene.sim.get_word(SlmpDevice::ZR, 12016), 0);

    // 128 語の行: 1 回のバッチ・1 回の 1401。
    let before = scene.sim.write_command_count();
    let (status, body) = admin_post(
        &scene.app.router,
        "/api/v1/values/batch",
        &writer,
        json!({ "writes": writes }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let results = body["writes"].as_array().expect("writes");
    assert_eq!(results.len(), 128);
    assert!(results.iter().all(|r| r["ok"] == true), "{body:?}");
    assert_eq!(
        scene.sim.write_command_count(),
        before + 1,
        "128 語は 1 回の 1401 のはず"
    );
    for i in 0..128u32 {
        assert_eq!(
            scene.sim.get_word(SlmpDevice::ZR, 11888 + i),
            (1000 + i) as u16,
            "ZR{}",
            11888 + i
        );
    }
    assert_eq!(scene.sim.get_word(SlmpDevice::ZR, 12016), 0);
    scene.finish();
}

// ---------------------------------------------------------------------------
// gx3sim（#1501 段 ②-c、gx3-scan-monitor#23）。起動・待ち合わせは `gx3sim_support`（時計の試験と共有）。
// `--slmp-write` は要らないので渡さない。
// ---------------------------------------------------------------------------

#[path = "gx3sim_support/mod.rs"]
mod gx3sim_support;
use gx3sim_support::Gx3sim;

/// gx3sim（`samples/structure-array-members.gx3`）を相手に、`@STORE[0].ID` が Good になり、
/// 存在しない名前は Bad になる。試験が自分で `127.0.0.1` に gx3sim を起動する（外から向け先は渡せない）。
/// `BANTO_GX3SIM_EXE`・`BANTO_GX3SIM_LABEL_SAMPLE` のどちらかが無ければ panic する（`--ignored` で
/// 明示して走らせるので黙って成功にしない）。gx3sim の準備完了は監視の `slmp_address` で確かめる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs gx3sim; set BANTO_GX3SIM_EXE and BANTO_GX3SIM_LABEL_SAMPLE"]
async fn labels_against_gx3sim_read_good_and_a_missing_name_is_bad() {
    let (exe, sample) = gx3sim_support::env_or_panic("BANTO_GX3SIM_LABEL_SAMPLE");
    let host = "127.0.0.1";
    let port = {
        let l = std::net::TcpListener::bind((host, 0)).expect("free port");
        l.local_addr().expect("addr").port()
    };
    let mut gx3sim = Gx3sim::spawn(&exe, &sample, port, &[]);
    if let Err(msg) = gx3sim.wait_ready(port).await {
        panic!("{msg}");
    }
    gx3sim.ensure_alive().expect("gx3sim alive");

    // 存在しない名前が同じ 041C に混ざると全部 Bad になるので、別々の接続（同じ gx3sim へ 2 本）で確かめる。
    let app = test_app("labels-gx3sim").await;
    let mut keys = Vec::new();
    // gx3sim は 041C の型 ID に INT（4）を返すので、`@STORE[0].ID` は i16 で登録する（u16 だと型の突き合わせで Bad）。
    for (conn_name, tag_name, address, data_type) in [
        ("line1", "store_id", "@STORE[0].ID", "i16"),
        ("line2", "ghost", "@NO_SUCH_LABEL", "u16"),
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
                "address": address, "dataType": data_type, "enabled": true,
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

    // 存在しない名前は（gx3sim が 0x40C0 を返し）read-now が「ラベル」の拒否の文言で失敗する。
    let (bad_path, bad_key) = &keys[1];
    let (status, body) = get_json(&app.router, &format!("{bad_path}/read-now"), bad_key).await;
    assert!(!status.is_success(), "{status} {body:?}");
    assert!(body.to_string().contains("ラベル"), "{status} {body:?}");
    gx3sim.ensure_alive().expect("gx3sim alive at the end");
}

/// gx3sim に `--slmp-label-write STORE[0].ID` を許して起動し、ハブの手動書き込みで `@STORE[0].ID` へ
/// 4321 を書く。書込みは gx3sim の END で効くので、スキャンを回し、read-now が 4321 を返すまで待つ。
/// 許していない `@STORE[1].ID` への書込みは gx3sim が 0xC056 で断る: 書く前の値を控え、失敗の文言に
/// `0xC056` があり、スキャンが回った後も値が変わらないことを確かめる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs gx3sim; set BANTO_GX3SIM_EXE and BANTO_GX3SIM_LABEL_SAMPLE"]
async fn a_label_written_through_the_hub_reads_back_from_gx3sim() {
    let (exe, sample) = gx3sim_support::env_or_panic("BANTO_GX3SIM_LABEL_SAMPLE");
    let host = "127.0.0.1";
    let port = {
        let l = std::net::TcpListener::bind((host, 0)).expect("free port");
        l.local_addr().expect("addr").port()
    };
    let mut gx3sim = Gx3sim::spawn(
        &exe,
        &sample,
        port,
        &["--scan-ms", "20", "--slmp-label-write", "STORE[0].ID"],
    );
    if let Err(msg) = gx3sim.wait_ready(port).await {
        panic!("{msg}");
    }
    // `--monitor` の gx3sim は停止で始まり、ラベルの書込みは END で効く。実行にしてスキャンを回す。
    if let Err(msg) = gx3sim.start_running().await {
        panic!("{msg}");
    }
    gx3sim.ensure_alive().expect("gx3sim alive");

    let app = test_app("labels-gx3sim-write").await;
    let (status, conn) = rest_post(
        &app,
        "/api/plc-connections",
        json!({
            "name": "line1", "protocol": "slmp", "enabled": true, "simulation": false,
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
    let mut ids = Vec::new();
    for (name, address) in [("allowed", "@STORE[0].ID"), ("denied", "@STORE[1].ID")] {
        let (status, body) = rest_post(
            &app,
            "/api/tags",
            json!({
                "name": name, "collectionGroupId": group["id"], "address": address,
                "dataType": "i16", "enabled": true, "writable": true,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        ids.push(body["id"].as_i64().expect("tag id"));
    }
    let key = issue_key(
        &app.router,
        &app.admin_token,
        "reader",
        &["read:line1.fast.*"],
    )
    .await;
    app.commit_and_start().await;
    let (status, body) = rest_post(&app, "/api/write-control/enable", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");

    let allowed_path = "/api/v1/values/line1.fast.allowed/read-now";
    let denied_path = "/api/v1/values/line1.fast.denied/read-now";
    let (status, body) = admin_write_via(&app, ids[0], json!(4321)).await;
    assert!(status.is_success(), "{status} {body:?}");
    assert_eq!(body["result"], "ok", "{body:?}");
    // 書込みは gx3sim の END で効く。read-now が 4321 を返すまで待つ。
    let last = std::cell::RefCell::new(Value::Null);
    let landed = wait_until(Duration::from_secs(3), || async {
        let (status, now) = get_json(&app.router, allowed_path, &key).await;
        let hit = status == StatusCode::OK && same_value(&now["v"], &json!(4321));
        *last.borrow_mut() = now;
        hit
    })
    .await;
    assert!(landed, "4321 should land at END: {:?}", last.into_inner());

    // 許していないラベルへの書込みは gx3sim が 0xC056 で断り、値は変わらない。
    let (status, before) = get_json(&app.router, denied_path, &key).await;
    assert_eq!(status, StatusCode::OK, "{before:?}");
    // read-now の値は数値を浮動小数点で返す（`123.0`）ので f64 で受ける。
    let old = before["v"].as_f64().expect("denied label value") as i64;
    let (status, body) = admin_write_via(&app, ids[1], json!(old + 1)).await;
    assert!(
        !status.is_success() && body["result"] != "ok",
        "not-allowed label must fail: {status} {body:?}"
    );
    assert!(
        body.to_string().to_lowercase().contains("0xc056"),
        "expected end code 0xC056: {status} {body:?}"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (status, after) = get_json(&app.router, denied_path, &key).await;
    assert_eq!(status, StatusCode::OK, "{after:?}");
    assert!(same_value(&after["v"], &json!(old)), "{after:?}");
    gx3sim.ensure_alive().expect("gx3sim alive at the end");
}
