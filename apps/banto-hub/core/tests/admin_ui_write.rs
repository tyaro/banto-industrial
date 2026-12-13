//! #1280 PR1a(docs/hub/hub-manual-write-design.md §4.2・§5・§6): 管理 UI の書き込みの
//! 呼び手 `WritePrincipal::AdminUi` が、外部の口と同じ関門を通り、違うのはレート制限と
//! 監査の列だけであることを、実際の `execute_write` の経路で確かめる(PLC が要らないので
//! internal タグを使う)。PR1b: 書き込み先の識別子(`admin_write_target` の `target`)を
//! 照合し、違えば送らずに `write_target_changed` の `rejected` の行を残す。
mod common;

use std::sync::Arc;
use std::time::Duration;

use banto_hub_core::{
    api_keys::{ApiKeyContext, ApiKeysService},
    audit::AuditActor,
    broker_glue::{BrokerSimRegistry, HubSessions},
    computed::{ComputedEngine, ServerTagStore},
    db::init_db,
    hub::CollectorManager,
    write_audit::WriteAuditService,
    write_control::WriteControl,
    write_path::{
        admin_write_target, execute_write, ExternalChannel, RequestedValue, WriteDeps, WriteMeta,
        WritePrincipal, WriteRejection,
    },
    write_rate::{WriteRateLimitConfig, WriteRateLimiter},
};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
    TagInput, TagService, MEM_CONNECTION_NAME, VIRTUAL_PROTOCOL,
};
use tokio::sync::{broadcast, Mutex};

/// 監査の行のうち、この試験が見る列。
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Row {
    channel: String,
    action: String,
    result: String,
    api_key_id: Option<i64>,
    actor_username: Option<String>,
    actor_id: Option<i64>,
    actor_kind: Option<String>,
    detail: Option<String>,
}

async fn last_row(pool: &sqlx::SqlitePool) -> Row {
    sqlx::query_as(
        "SELECT channel, action, result, api_key_id, actor_username, actor_id, actor_kind, \
         detail FROM hub_write_audit ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_ui_writes_share_the_gates_and_differ_only_in_rate_limit_and_audit() {
    tokio::time::timeout(Duration::from_secs(30), run())
        .await
        .unwrap();
}

async fn run() {
    let env = common::TempEnv::new("hub-admin-ui-write", "pr1a");
    let pool = init_db(env.registry_path()).await.unwrap();
    let mem = PlcConnectionService::new(pool.clone())
        .create(PlcConnectionInput {
            name: MEM_CONNECTION_NAME.to_string(),
            protocol: VIRTUAL_PROTOCOL.to_string(),
            host: String::new(),
            port: 0,
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "low_high".to_string(),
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
            plc_connection_id: mem.id,
            period_ms: 1_000,
            enabled: true,
            default_writable: true,
            query_sql: None,
        })
        .await
        .unwrap();
    let tag_row = TagService::new(pool.clone())
        .create(TagInput {
            comment: None,
            name: "a".into(),
            collection_group_id: group.id,
            address: String::new(),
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
            write_kind: None,
            tag_kind: "internal".into(),
            expression: None,
            retain: false,
            expected_revision: None,
        })
        .await
        .unwrap();
    let tag = format!("{MEM_CONNECTION_NAME}.g.a");

    let manager = Arc::new(CollectorManager::new(
        pool.clone(),
        env.data_dir(),
        Arc::new(banto_tstore::SystemClock),
        banto_collect::CollectorOptions::default(),
        Arc::new(HubSessions::new(
            banto_broker::BackoffConfig::default(),
            common::no_io_drivers(),
        )),
        Arc::new(BrokerSimRegistry::new()),
        Arc::new(ComputedEngine::new(Arc::new(ServerTagStore::new()))),
    ));
    manager
        .commit_catalog(&banto_collect::RegistrySnapshot::load(&pool).await.unwrap())
        .await
        .unwrap();

    let keys = ApiKeysService::new(pool.clone());
    let issued = keys
        .issue("writer", vec![format!("write:{tag}")], None)
        .await
        .unwrap();
    let ctx = ApiKeyContext {
        id: issued.id,
        name: "writer".into(),
        prefix: issued.prefix.clone(),
        scopes: vec![format!("write:{tag}")],
        mode: Some(banto_api_keys::ApiKeyMode::Legacy),
        last_used_at_ms: None,
    };
    let audit = WriteAuditService::new(pool.clone());
    let control = WriteControl::new(false);
    // 1 タグ 1 回で埋まる制限(2 回目で超える)。
    let limiter = Mutex::new(WriteRateLimiter::new(WriteRateLimitConfig {
        window: Duration::from_secs(60),
        global_max: 30,
        per_tag_max: 1,
    }));
    let (events, _) = broadcast::channel(16);
    let deps = WriteDeps {
        manager: &manager,
        collection_controller: None,
        api_keys: &keys,
        write_audit: &audit,
        write_control: &control,
        rate_limiter: &limiter,
        events: &events,
    };
    let actor = AuditActor {
        username: "admin".to_string(),
        id: Some(1),
        uid: None,
        role: "admin".to_string(),
        kind: "grant:localAdmin".to_string(),
    };
    // PR1b: 確認のモーダルが読む書き込み先の識別子。
    let view = admin_write_target(&deps, tag_row.id).await.unwrap();
    assert!(
        !view.writable && view.reason == Some("writes_disabled"),
        "{view:?}"
    );
    assert_eq!(
        view.destination, None,
        "internal タグは送り先の種類を持たない"
    );
    let admin_ui = WritePrincipal::AdminUi {
        actor: &actor,
        expected_target: &view.target,
    };
    let stale = WritePrincipal::AdminUi {
        actor: &actor,
        expected_target: "0000",
    };
    let rest = WritePrincipal::ApiKey {
        ctx: &ctx,
        channel: ExternalChannel::Rest,
    };
    async fn write(
        deps: &WriteDeps<'_>,
        principal: WritePrincipal<'_>,
        tag: String,
    ) -> banto_hub_core::write_path::WriteOutcome {
        execute_write(
            deps,
            principal,
            &tag,
            Some(RequestedValue::Num(5.0)),
            &WriteMeta::default(),
        )
        .await
    }
    let admin_row = |result: &str, detail: Option<&str>| Row {
        channel: "admin_ui".into(),
        action: "write".into(),
        result: result.into(),
        api_key_id: None,
        actor_username: Some("admin".into()),
        actor_id: Some(1),
        actor_kind: Some("grant:localAdmin".into()),
        detail: detail.map(str::to_string),
    };

    // 関門 3(受付 off)は呼び手で変わらない: `suppressed_disabled` の行が管理 UI の列で残る。
    let outcome = write(&deps, admin_ui, tag.clone()).await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::WritesDisabled)),
        "{:?}",
        outcome.result
    );
    assert_eq!(
        last_row(&pool).await,
        admin_row("suppressed_disabled", None)
    );
    control.enable();

    // 確認した書き込み先と違えば送らない: `write_target_changed` の `rejected` の行。
    let outcome = write(&deps, stale, tag.clone()).await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::WriteTargetChanged(_))),
        "{:?}",
        outcome.result
    );
    assert_eq!(outcome.audit_id, None);
    assert_eq!(
        last_row(&pool).await,
        admin_row("rejected", Some("write_target_changed"))
    );

    // 定義上の拒否(catalog に無い)も、管理 UI の列で 1 件の行になる(拒否の表を通さない)。
    let outcome = write(&deps, admin_ui, format!("{MEM_CONNECTION_NAME}.g.nope")).await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::NotFound)),
        "{:?}",
        outcome.result
    );
    assert_eq!(
        last_row(&pool).await,
        admin_row("rejected", Some("not_found"))
    );

    // 書ける: 監査の行は API キーの列が空で、操作者の列が入る。
    let outcome = write(&deps, admin_ui, tag.clone()).await;
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    let audit_id = outcome.audit_id.expect("log-before-write row");
    let row = last_row(&pool).await;
    assert_eq!(row, admin_row("ok", None));
    let id: i64 = sqlx::query_scalar("SELECT MAX(id) FROM hub_write_audit")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(id, audit_id);

    // 同じ `WriteRateLimiter` に数える: 2 回目は 429 相当。API キーは止めず、
    // `rate_limit_tripped` の行も残さない(`suppressed_rate_limited` の行だけ)。
    let outcome = write(&deps, admin_ui, tag.clone()).await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::RateLimited)),
        "{:?}",
        outcome.result
    );
    assert_eq!(outcome.audit_id, None);
    let row = last_row(&pool).await;
    assert_eq!(
        (
            row.channel.as_str(),
            row.action.as_str(),
            row.result.as_str()
        ),
        ("admin_ui", "write", "suppressed_rate_limited")
    );
    assert_eq!(row.api_key_id, None);
    assert_eq!(row.actor_username.as_deref(), Some("admin"));
    let tripped: Option<String> =
        sqlx::query_scalar("SELECT tripped_at FROM api_keys WHERE id = ?")
            .bind(issued.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(tripped, None, "an admin UI write never trips an API key");
    let tripped_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM hub_write_audit WHERE action = 'rate_limit_tripped'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(tripped_rows, 0);

    // 数は共有する: 人の書き込みで埋まった後の API キーの書き込みは、今までどおり
    // キーを止めて `rate_limit_tripped` を残す(外部の口の挙動は変わらない)。
    let outcome = write(&deps, rest, tag.clone()).await;
    assert!(
        matches!(outcome.result, Err(WriteRejection::RateLimited)),
        "{:?}",
        outcome.result
    );
    let row = last_row(&pool).await;
    assert_eq!(
        (
            row.channel.as_str(),
            row.action.as_str(),
            row.result.as_str()
        ),
        ("rest", "rate_limit_tripped", "suppressed_rate_limited")
    );
    assert_eq!(row.api_key_id, Some(issued.id));
    assert_eq!(row.actor_username, None);
    let tripped: Option<String> =
        sqlx::query_scalar("SELECT tripped_at FROM api_keys WHERE id = ?")
            .bind(issued.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(tripped.is_some(), "an API key write still trips the key");

    common::shutdown_test_app(&manager, &pool);
}
