//! 版 2 の宣言: グループの書込みの許可、「以前の設定で読み取り専用」の印、管理元の指紋
//! （docs/simple-tag-setup-design.md §4.3〜§4.5）。
use super::super::group_write_permission::{send, start, switch, tag_id};
use super::*;
use crate::audit::AuditActor;
use crate::config_bundle::{ownership::Carry, snapshot::Target};
use crate::hub::group_write::{Request as PermissionRequest, SwitchError};
use axum::http::Request;
use banto_core::BantoError;

const VALUE: &str = "/api/v1/values/line1.fast.count";

/// `line1.fast` に通常のタグ `count`（D100）と `other`（D101）。ワード列と生存信号は無い。
fn plain(writable: bool) -> Value {
    let mut body = declaration();
    body["groups"] = json!([group("fast", writable)]);
    body["tags"] = json!([tag("count", "D100"), tag("other", "D101")]);
    body
}

fn group(name: &str, writable: bool) -> Value {
    json!({"connection":"line1","name":name,"periodMs":1000,"enabled":true,"writable":writable,
        "publication":{"rest":true,"grpc":true,"opcua":true,"mcp":true,"mqtt":true}})
}

fn tag(name: &str, address: &str) -> Value {
    json!({"connection":"line1","group":"fast","name":name,"address":address,
        "dataType":"i16","enabled":true,"writeKind":"normal"})
}

fn heartbeat(name: &str, address: &str) -> Value {
    let mut row = tag(name, address);
    row["writeKind"] = json!("heartbeat");
    row
}

/// 確認してから適用する。
async fn put(env: &TestEnv, body: &Value) -> Value {
    let (etag, _) = preview(env, body.clone()).await;
    let reply = apply(env, body, &etag, StatusCode::OK).await;
    assert_eq!(reply["saved"], true, "{reply}");
    reply
}

/// 確認が 422 で断られる位置と理由。
async fn refused(env: &TestEnv, body: &Value) -> (String, String) {
    let (status, reply) = admin_put(&env.router, PATH, &env.admin_token, body.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    let error = &reply["field_errors"][0];
    let text = |key: &str| error[key].as_str().unwrap().to_owned();
    (text("field"), text("message"))
}

async fn execute(env: &TestEnv, sql: &'static str) {
    sqlx::query(sql).execute(&env.pool).await.unwrap();
}

/// 前の版の束が書込み不可で作ったタグの形にする（印があり、管理元の指紋はその内容と合う）。
pub(super) async fn mark(env: &TestEnv, sql: &'static str) {
    let mut tx = env.pool.begin().await.unwrap();
    let ids = sqlx::query_scalar("SELECT id FROM tags")
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    let target = Target::tags(&ids.into_iter().collect());
    let carry = Carry::before(&mut tx, target).await.unwrap();
    sqlx::query(sql).execute(&mut *tx).await.unwrap();
    carry.after(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
}

fn read_only(names: &[&str]) -> Value {
    names
        .iter()
        .map(|name| json!({"connection":"line1","group":"fast","name":name}))
        .collect()
}

fn removed(reply: &Value) -> Vec<(String, String)> {
    let mut rows: Vec<_> = reply["remove"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let text = |key: &str| v[key].as_str().unwrap().to_owned();
            (text("kind"), text("name"))
        })
        .collect();
    rows.sort_unstable();
    rows
}

fn prune_all() -> Value {
    json!({"version":2,"bundle":"app-main","prune":true,
        "connections":[],"groups":[],"tags":[],"wordBlocks":[]})
}

async fn permission_path(env: &TestEnv, name: &str) -> (i64, String) {
    let id = sqlx::query_scalar("SELECT id FROM collection_groups WHERE name=?")
        .bind(name)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    (id, format!("/api/collection-groups/{id}/write-permission"))
}

async fn permission_audit(env: &TestEnv) -> Value {
    last_audit(env).await["groupWritableChanges"].clone()
}

async fn last_audit(env: &TestEnv) -> Value {
    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE resource='config_bundle' AND result='ok'
         ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&env.pool)
    .await
    .unwrap();
    serde_json::from_str(&detail).unwrap()
}

#[tokio::test]
async fn old_rows_are_refused_everywhere_without_saving() {
    let env = test_env().await;
    let before = counts_and_revision(&env).await;
    let mut version = plain(true);
    version["version"] = json!(1);
    let mut missing = plain(true);
    missing["groups"][0]
        .as_object_mut()
        .unwrap()
        .remove("writable");
    let mut extra = plain(true);
    extra["tags"][1]["writable"] = json!(false);
    for (body, field) in [
        (version, "version"),
        (missing, "groups[0].writable"),
        (extra, "tags[1].writable"),
    ] {
        assert_eq!(refused(&env, &body).await.0, field);
        let correction =
            json!({"expectedSavedRevision":"x","reason":"直す","configuration":body.clone()});
        for (path, body) in [
            (APPLY, &body),
            ("/api/config-bundle/correction?dryRun=true", &correction),
            ("/api/config-bundle/correction?dryRun=false", &correction),
        ] {
            let (status, reply) =
                admin_put(&env.router, path, &env.admin_token, body.clone()).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {reply}");
            assert_eq!(reply["field_errors"][0]["field"], field, "{path}");
        }
    }
    assert_eq!(counts_and_revision(&env).await, before);
}

/// 宣言の許可が、適用した後の REST の書込みにそのまま効く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_declared_permission_opens_and_closes_the_write_route() {
    let env = test_env().await;
    let (_, key) =
        super::super::common::legacy_api_key(&env.pool, "w", &["read", "write:line1.fast.count"])
            .await;
    let key = key["key"].as_str().unwrap().to_owned();
    let (status, _) = admin_post(
        &env.router,
        "/api/write-control/enable",
        &env.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // 偽のドライバのセッションがつながる相手。
    let device = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let plain = |writable| {
        let mut body = plain(writable);
        body["connections"][0]["settings"] =
            json!({"host":"127.0.0.1","port":device.local_addr().unwrap().port()});
        body
    };
    for writable in [false, true, false, true] {
        let reply = put(&env, &plain(writable)).await;
        assert_eq!(reply["applied"], true, "{reply}");
        let (_, same) = preview(&env, plain(writable)).await;
        for field in ["add", "change", "remove"] {
            assert_eq!(same[field], json!([]), "{same}");
        }
        start(&env).await;
        let mut result = (StatusCode::OK, Value::Null);
        // 開始の直後は、セッションがつながるまで 502・503 になる。
        for _ in 0..200 {
            result = admin_post(&env.router, VALUE, &key, json!({"v":1})).await;
            if !result.0.is_server_error() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let expected = if writable {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        assert_eq!(result.0, expected, "{}", result.1);
        let (status, _) = admin_post(
            &env.router,
            "/api/collection/stop",
            &env.admin_token,
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    env.manager.shutdown().await;
}

/// 許可だけの変更は、グループのほかの欄とタグの行の版を動かさず、監査に前後を残す。
#[tokio::test]
async fn a_permission_change_touches_nothing_else_and_is_audited() {
    let env = test_env().await;
    let mut body = plain(true);
    body["groups"]
        .as_array_mut()
        .unwrap()
        .push(group("slow", false));
    put(&env, &body).await;
    assert_eq!(permission_audit(&env).await, Value::Null);
    let rows = async || {
        sqlx::query_as::<_, (String, i64, i64, bool, bool)>(
            "SELECT t.name,t.revision,g.period_ms,g.enabled,t.writable FROM tags t
             JOIN collection_groups g ON g.id=t.collection_group_id ORDER BY t.id",
        )
        .fetch_all(&env.pool)
        .await
        .unwrap()
    };
    let before = rows().await;
    assert_eq!(before.len(), 2);

    body["groups"][0]["writable"] = json!(false);
    let (_, diff) = preview(&env, body.clone()).await;
    let changes = diff["change"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{diff}");
    assert_eq!(
        (
            &changes[0]["field"],
            &changes[0]["before"],
            &changes[0]["after"]
        ),
        (&json!("writable"), &json!(true), &json!(false))
    );
    put(&env, &body).await;
    assert_eq!(rows().await, before);
    assert_eq!(
        permission_audit(&env).await,
        json!([{"connection":"line1","group":"fast","before":true,"after":false}])
    );
    body["groups"][0]["periodMs"] = json!(500);
    put(&env, &body).await;
    assert_eq!(permission_audit(&env).await, Value::Null);
    // 束から変えた許可は、手動の変更ではない。
    assert_eq!(removed(&preview(&env, prune_all()).await.1).len(), 5);
}

/// 印だけが理由で書けないタグを、宣言の有無によらず、どの応答でも示す。印は外さない。
#[tokio::test]
async fn marks_stay_and_are_reported_in_every_reply() {
    let env = test_env().await;
    let body = plain(true);
    assert_eq!(put(&env, &body).await["readOnlyTags"], json!([]));
    execute(&env, "UPDATE tags SET writable=0").await;

    let mut partial = body.clone();
    partial["tags"] = json!([tag("count", "D102")]);
    let (etag, shown) = preview(&env, partial.clone()).await;
    assert_eq!(shown["readOnlyTags"], read_only(&["count", "other"]));
    assert_eq!(preview(&env, partial.clone()).await.0, etag);
    let saved = apply(&env, &partial, &etag, StatusCode::OK).await;
    assert_eq!(saved["readOnlyTags"], shown["readOnlyTags"]);
    let (etag, _) = preview(&env, partial.clone()).await;
    let same = apply(&env, &partial, &etag, StatusCode::OK).await;
    assert_eq!(same["saved"], false);
    assert_eq!(same["readOnlyTags"], shown["readOnlyTags"]);
    let marked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tags WHERE writable=0")
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(marked, 2);
    assert!(
        !env.manager
            .tag_map()
            .get("line1.fast.count")
            .unwrap()
            .writable
    );

    // 許可しないグループと、宣言に無いグループのタグは数えない。
    for body in [plain(false), declaration()] {
        assert_eq!(preview(&env, body).await.1["readOnlyTags"], json!([]));
    }
}

/// 宣言に無いグループのタグは、宣言したものだけを、保存済みの許可で判定する。
#[tokio::test]
async fn declared_tags_in_a_saved_group_are_reported_as_marked() {
    let env = test_env().await;
    put(&env, &plain(true)).await;
    execute(&env, "UPDATE tags SET writable=0 WHERE name='count'").await;

    let mut only_tags = plain(true);
    only_tags["connections"] = json!([]);
    only_tags["groups"] = json!([]);
    only_tags["tags"] = json!([tag("count", "D102"), tag("other", "D101")]);
    let (etag, shown) = preview(&env, only_tags.clone()).await;
    assert_eq!(shown["readOnlyTags"], read_only(&["count"]));
    let saved = apply(&env, &only_tags, &etag, StatusCode::OK).await;
    assert_eq!(saved["readOnlyTags"], read_only(&["count"]));
    let (etag, _) = preview(&env, only_tags.clone()).await;
    let same = apply(&env, &only_tags, &etag, StatusCode::OK).await;
    assert_eq!(same["saved"], false);
    assert_eq!(same["readOnlyTags"], read_only(&["count"]));

    // 宣言に無いタグは出さない。
    let mut other = only_tags.clone();
    other["tags"] = json!([tag("other", "D101")]);
    assert_eq!(preview(&env, other).await.1["readOnlyTags"], json!([]));

    // 保存済みのグループが不許可なら出さない。
    put(&env, &plain(false)).await;
    assert_eq!(preview(&env, only_tags).await.1["readOnlyTags"], json!([]));
}

/// この適用で消えるタグと、ドライバに書込みの能力が無いタグは、印だけが理由ではない。
#[tokio::test]
async fn removed_tags_and_read_only_drivers_are_not_reported_as_marked() {
    let env = test_env().await;
    put(&env, &plain(true)).await;
    mark(&env, "UPDATE tags SET writable=0").await;
    let mut body = plain(true);
    body["tags"].as_array_mut().unwrap().truncate(1);
    body["wordBlocks"] = json!([]);
    body["prune"] = json!(true);
    let (_, shown) = preview(&env, body).await;
    assert_eq!(removed(&shown), [("tag".into(), "other".into())]);
    assert_eq!(shown["readOnlyTags"], read_only(&["count"]));

    let env = test_env_with_drivers(crate::test_support::drivers_with_read_only_slmp()).await;
    put(&env, &plain(true)).await;
    execute(&env, "UPDATE tags SET writable=0").await;
    let (_, shown) = preview(&env, plain(true)).await;
    assert_eq!(shown["readOnlyTags"], json!([]));
}

/// 適用した後に書けない生存信号が新しく生まれる宣言を、確認の段階で断る。
#[tokio::test]
async fn the_preview_refuses_a_heartbeat_that_would_stop() {
    let env = test_env().await;
    let mut body = plain(true);
    body["tags"] = json!([heartbeat("alive", "D100"), tag("count", "D101")]);
    put(&env, &body).await;
    let before = configuration_rows(&env).await;

    // 宣言したタグ。
    let mut off = body.clone();
    off["groups"][0]["writable"] = json!(false);
    assert_eq!(refused(&env, &off).await.0, "tags[0].writeKind");
    // 宣言に無いタグ。
    off["tags"] = json!([tag("count", "D101")]);
    let (field, message) = refused(&env, &off).await;
    assert_eq!(field, "groups[0].writable");
    assert!(message.contains("（alive）"), "{message}");
    // 印の残るタグを生存信号にする。
    execute(&env, "UPDATE tags SET writable=0 WHERE name='count'").await;
    let mut marked = body.clone();
    marked["tags"][1] = heartbeat("count", "D101");
    assert_eq!(refused(&env, &marked).await.0, "tags[1].writeKind");
    assert_eq!(configuration_rows(&env).await, before);

    // この適用で消える生存信号は、断る理由にしない。
    off["prune"] = json!(true);
    off["wordBlocks"] = json!([]);
    let (_, shown) = preview(&env, off).await;
    assert_eq!(removed(&shown), [("tag".into(), "alive".into())]);
}

/// 更新時の移行がグループの許可を決めても、束の行は消せるまま。手で変えた行は消えない。
#[tokio::test]
async fn rows_of_the_previous_version_stay_owned_after_the_upgrade() {
    let env = test_env().await;
    let mut body = plain(true);
    body["groups"]
        .as_array_mut()
        .unwrap()
        .push(group("edited", true));
    let mut row = tag("kept", "D103");
    row["group"] = json!("edited");
    body["tags"].as_array_mut().unwrap().push(row);
    put(&env, &body).await;
    mark(&env, "UPDATE tags SET writable=0").await;
    execute(
        &env,
        "UPDATE collection_groups SET period_ms=500 WHERE name='edited'",
    )
    .await;
    execute(&env, "DELETE FROM hub_group_write_permission_migration").await;
    crate::write_permission::migration::run(&env.pool, Some(env.manager.registry()))
        .await
        .unwrap();
    let stored: Vec<bool> = sqlx::query_scalar("SELECT writable FROM collection_groups")
        .fetch_all(&env.pool)
        .await
        .unwrap();
    assert_eq!(stored, [false, false]);
    // `edited` は移行の前から手で変えてあるので、移行の後も束のものに戻らない。
    let kinds = |rows: &[(&str, &str)]| -> Vec<(String, String)> {
        rows.iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect()
    };
    let owned = kinds(&[
        ("connection", "line1"),
        ("group", "fast"),
        ("tag", "count"),
        ("tag", "kept"),
        ("tag", "other"),
    ]);
    assert_eq!(removed(&preview(&env, prune_all()).await.1), owned);

    // 専用の口での切り替えは、手動の変更。
    let (_, path) = permission_path(&env, "fast").await;
    assert_eq!(switch(&env, &path, true).await.0, StatusCode::OK);
    let left = removed(&preview(&env, prune_all()).await.1);
    assert!(!left.contains(&("group".into(), "fast".into())), "{left:?}");
}

/// 印を外しても、束の行は消せるまま。手で変えた行は消えない。
#[tokio::test]
async fn clearing_a_mark_keeps_the_ownership_of_untouched_rows() {
    let env = test_env().await;
    let mut body = plain(true);
    body["tags"]
        .as_array_mut()
        .unwrap()
        .push(tag("kept", "D102"));
    put(&env, &body).await;
    mark(&env, "UPDATE tags SET writable=0").await;
    execute(&env, "UPDATE tags SET comment='edited' WHERE name='other'").await;
    let owners = async || {
        sqlx::query_as::<_, (String, i64, String, String)>(
            "SELECT kind,resource_id,bundle,definition_hash FROM hub_config_bundle_owners
             WHERE kind<>'tag' OR resource_id<>(SELECT id FROM tags WHERE name='count')
             ORDER BY kind,resource_id",
        )
        .fetch_all(&env.pool)
        .await
        .unwrap()
    };
    let before = owners().await;
    assert_eq!(before.len(), 4);
    let (id, path) = permission_path(&env, "fast").await;
    let shown = env.manager.group_write_permission(id).await.unwrap();
    let shown = serde_json::to_value(shown).unwrap();
    let ids = [tag_id(&env, "count").await, tag_id(&env, "other").await];
    let (status, reply) = send(
        &env,
        Request::post(format!("{path}/clear-read-only")),
        &env.admin_token,
        shown["confirmation"].as_str(),
        json!({ "tagIds": ids }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    // 対象外の `kept` と、手で変えた `other` の記録は変わらない。
    assert_eq!(owners().await, before);
    let mut empty = prune_all();
    empty["connections"] = plain(true)["connections"].clone();
    empty["groups"] = plain(true)["groups"].clone();
    let (etag, shown) = preview(&env, empty.clone()).await;
    assert_eq!(
        removed(&shown),
        [
            ("tag".into(), "count".into()),
            ("tag".into(), "kept".into())
        ]
    );
    let reply = apply(&env, &empty, &etag, StatusCode::OK).await;
    assert_eq!(reply["applied"], true);
    let left: Vec<String> = sqlx::query_scalar("SELECT name FROM tags")
        .fetch_all(&env.pool)
        .await
        .unwrap();
    assert_eq!(left, ["other"]);
}

/// `plain(true)` に、`slow` グループとそのタグ `aside`（D103）を足したもの。
fn with_slow() -> Value {
    let mut body = plain(true);
    body["groups"]
        .as_array_mut()
        .unwrap()
        .push(group("slow", true));
    let mut row = tag("aside", "D103");
    row["group"] = json!("slow");
    body["tags"].as_array_mut().unwrap().push(row);
    body
}

/// 切り替えの確定を失敗させて、グループの書込みを止める。DB は許可のまま。
async fn hold(env: &TestEnv, name: &str) {
    env.manager.roll_back_next_permission_for_test();
    let (_, path) = permission_path(env, name).await;
    let (status, _) = switch(env, &path, false).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}

fn held(names: &[&str]) -> Value {
    names
        .iter()
        .map(|name| json!({"connection":"line1","group":name}))
        .collect()
}

/// `newlyWritable` の 1 グループ。経路は全部公開。
fn newly(connection: &str, group: &str, tags: &[&str]) -> Value {
    json!({"connection":connection,"group":group,"tags":tags,"writeRoutes":["rest","grpc","mcp"]})
}

fn writable(env: &TestEnv, tag: &str) -> Option<bool> {
    env.manager.tag_map().get(tag).map(|entry| entry.writable)
}

/// 確定できずに止めたグループは、宣言した束が反映まで済んだときだけ、宣言した許可で動き始める。
/// 反映に失敗している間は、どのタグも外に見えない。
#[tokio::test]
async fn a_held_group_follows_the_bundle_only_after_it_is_reflected() {
    let env = test_env().await;
    let mut body = with_slow();
    put(&env, &body).await;
    for name in ["fast", "slow"] {
        hold(&env, name).await;
    }
    assert_eq!(writable(&env, "line1.fast.count"), Some(false));

    // 差分が無ければ解けず、反映済みとも言わない。
    let revision = preview(&env, body.clone()).await.1["savedRevision"].clone();
    let mut reapply = session_request(
        "POST",
        "/api/collection/reapply",
        Some(&env.admin_token),
        None,
    );
    reapply.headers_mut().insert(
        "x-banto-expected-saved-revision",
        revision.as_str().unwrap().parse().unwrap(),
    );
    let (status, _) = session_call(&env.router, reapply).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(writable(&env, "line1.fast.count"), Some(false));
    let (_, shown) = preview(&env, body.clone()).await;
    assert_eq!(shown["appliedRevision"], revision);
    assert_eq!(shown["applied"], false);

    // `fast` だけを宣言して変える。まず反映に失敗させる。
    body["groups"].as_array_mut().unwrap().truncate(1);
    body["tags"].as_array_mut().unwrap().truncate(2);
    body["groups"][0]["periodMs"] = json!(500);
    execute(
        &env,
        "CREATE TRIGGER fail_reflect BEFORE DELETE ON hub_config_bundle_pending
         BEGIN SELECT RAISE(ABORT,'fail'); END",
    )
    .await;
    // 待機中の管理画面の書込みも、適用の後は送らない。
    let (_, waiting, _) = env.manager.write_catalog(None);
    let reply = put(&env, &body).await;
    assert_eq!(reply["applied"], false);
    assert!(!waiting.is_current());
    assert!(env
        .manager
        .published(crate::hub::Route::Rest)
        .get("line1.fast.count")
        .is_none());
    let (visible, ..) = env.manager.write_catalog(None);
    assert!(visible.get("line1.fast.count").is_none());

    execute(&env, "DROP TRIGGER fail_reflect").await;
    let mut reapply = session_request(
        "POST",
        "/api/collection/reapply",
        Some(&env.admin_token),
        None,
    );
    reapply.headers_mut().insert(
        "x-banto-expected-saved-revision",
        reply["savedRevision"].as_str().unwrap().parse().unwrap(),
    );
    let (status, _) = session_call(&env.router, reapply).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(writable(&env, "line1.fast.count"), Some(true));
    assert_eq!(writable(&env, "line1.slow.aside"), Some(false));
    assert_eq!(preview(&env, body).await.1["applied"], true);
}

/// 確認の後に起きた停止と、起き直した停止は、確認し直すまで解けない。止めると `appliedRevision` は
/// null になり、起動の直後も null なので、応答の中身だけでは区別できない。
#[tokio::test]
async fn a_confirmation_does_not_release_a_later_hold() {
    let env = test_env().await;
    // 起動してから一度も適用していない Hub にある設定。
    for sql in [
        "INSERT INTO plc_connections(name,protocol,enabled,simulation,settings)
         VALUES('line1','slmp',1,0,'{\"host\":\"192.0.2.10\",\"port\":5007}')",
        "INSERT INTO collection_groups(name,plc_connection_id,period_ms,enabled,writable)
         SELECT 'fast',id,1000,1,1 FROM plc_connections WHERE name='line1'",
        "INSERT INTO tags(name,collection_group_id,address,data_type,enabled,writable,write_kind)
         SELECT n.column1,g.id,n.column2,'i16',1,1,'normal' FROM collection_groups g,
           (VALUES('count','D100'),('other','D101')) n WHERE g.name='fast'",
    ] {
        execute(&env, sql).await;
    }
    let saved = banto_collect::RegistrySnapshot::load(&env.pool)
        .await
        .unwrap();
    env.manager.commit_catalog(&saved).await.unwrap();
    assert_eq!(writable(&env, "line1.fast.count"), Some(true));

    let confirm = async |body: &Value| {
        let (etag, shown) = preview(&env, body.clone()).await;
        assert_eq!(shown["appliedRevision"], Value::Null);
        assert_eq!(shown["applied"], false);
        etag
    };
    let refuse = async |body: &Value, etag: &str| {
        let (status, _) = submit(&env, body, etag).await;
        assert_eq!(status, StatusCode::PRECONDITION_FAILED);
        assert_eq!(writable(&env, "line1.fast.count"), Some(false));
    };
    let mut body = plain(true);
    body["groups"][0]["periodMs"] = json!(500);
    let unheld = confirm(&body).await;
    hold(&env, "fast").await;
    refuse(&body, &unheld).await;
    // 1 回目は起動の直後、2 回目は適用が済んだ後の停止。
    for period in [500, 200] {
        body["groups"][0]["periodMs"] = json!(period);
        hold(&env, "fast").await;
        let old = confirm(&body).await;
        hold(&env, "fast").await;
        refuse(&body, &old).await;
        let etag = confirm(&body).await;
        let reply = apply(&env, &body, &etag, StatusCode::OK).await;
        assert_eq!(reply["applied"], true, "{reply}");
        assert_eq!(writable(&env, "line1.fast.count"), Some(true));
    }
}

/// 反映に失敗した適用では停止は解けない。そのグループを宣言しない是正が成功しても、止めたまま。
#[tokio::test]
async fn a_failed_reflection_does_not_release_a_hold() {
    let env = test_env().await;
    let mut body = with_slow();
    put(&env, &body).await;
    hold(&env, "fast").await;
    body["groups"][0]["periodMs"] = json!(500);
    execute(
        &env,
        "CREATE TRIGGER fail_reflect BEFORE DELETE ON hub_config_bundle_pending
         BEGIN SELECT RAISE(ABORT,'fail'); END",
    )
    .await;
    let reply = put(&env, &body).await;
    assert_eq!(reply["applied"], false);
    assert_eq!(reply["heldGroups"], held(&["fast"]));

    execute(&env, "DROP TRIGGER fail_reflect").await;
    body["groups"] = json!([group("slow", true)]);
    body["groups"][0]["periodMs"] = json!(500);
    body["tags"].as_array_mut().unwrap().drain(..2);
    let correction = json!({"expectedSavedRevision":reply["savedRevision"],
        "reason":"周期を修正","configuration":body});
    let etag = recovery::check(&env, &correction).await;
    let reply = recovery::correct(&env, &correction, &etag, StatusCode::OK).await;
    assert_eq!(reply["applied"], true, "{reply}");
    assert!(!env.manager.bundle_pending());
    assert_eq!(writable(&env, "line1.slow.aside"), Some(true));
    assert_eq!(writable(&env, "line1.fast.count"), Some(false));
}

/// 宣言したタグのグループが止まっていれば、グループを宣言しなくても、反映が済んでも反映済みと
/// 言わない。停止は解かない。関係の無いグループの停止では偽にしない。
#[tokio::test]
async fn a_hold_on_a_declared_tags_group_is_not_reported_as_applied() {
    let env = test_env().await;
    let mut body = with_slow();
    put(&env, &body).await;
    hold(&env, "fast").await;

    body["connections"] = json!([]);
    body["groups"] = json!([]);
    body["tags"] = json!([tag("count", "D102")]);
    let reply = put(&env, &body).await;
    assert_eq!(reply["applied"], false, "{reply}");
    assert_eq!(reply["appliedRevision"], reply["savedRevision"], "{reply}");
    assert!(
        !reply["blockers"]
            .as_array()
            .unwrap()
            .contains(&json!("reflectionPending")),
        "{reply}"
    );
    assert_eq!(writable(&env, "line1.fast.count"), Some(false));
    let (_, same) = preview(&env, body.clone()).await;
    assert_eq!(same["change"], json!([]), "{same}");
    assert_eq!(same["applied"], false, "{same}");

    let mut row = tag("aside", "D104");
    row["group"] = json!("slow");
    body["tags"] = json!([row]);
    let reply = put(&env, &body).await;
    assert_eq!(reply["applied"], true, "{reply}");
    assert_eq!(writable(&env, "line1.fast.count"), Some(false));
}

/// 反映待ちになる前に入口を通り、鍵を待っていた専用の口の操作は、反映が失敗した後も断る。
/// 停止は、版を指定した再反映で宣言した束が反映されるまで解けない。
#[tokio::test]
async fn a_queued_permission_change_is_refused_while_the_reflection_is_pending() {
    let env = test_env().await;
    let mut body = with_slow();
    put(&env, &body).await;
    hold(&env, "fast").await;
    let (id, _) = permission_path(&env, "fast").await;
    let shown = env.manager.group_write_permission(id).await.unwrap();
    let shown = serde_json::to_value(shown).unwrap();
    let request: PermissionRequest = serde_json::from_value(json!({"writable":true})).unwrap();

    // `fast` は宣言に入れたまま変えず、`slow` の周期だけを変える。
    body["groups"][1]["periodMs"] = json!(500);
    execute(
        &env,
        "CREATE TRIGGER fail_reflect BEFORE DELETE ON hub_config_bundle_pending
         BEGIN SELECT RAISE(ABORT,'fail'); END",
    )
    .await;
    let reply = put(&env, &body).await;
    assert_eq!(reply["applied"], false);

    let audits = async || -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE resource='group_write_permission'")
            .fetch_one(&env.pool)
            .await
            .unwrap()
    };
    let before = audits().await;
    let refused = |error: SwitchError| match error {
        SwitchError::Banto(BantoError::Conflict { message, .. }) => {
            assert!(message.starts_with("設定の再反映が必要です。"), "{message}")
        }
        _ => panic!("反映待ちの Conflict ではない"),
    };
    refused(
        env.manager
            .replace_group_write_permission(
                id,
                request,
                shown["confirmation"].as_str().unwrap(),
                &AuditActor::account("testadmin", 1, None, "admin"),
            )
            .await
            .expect_err("refused"),
    );
    let tag = tag_id(&env, "count").await;
    refused(
        env.manager
            .clear_read_only_for_test(id, tag)
            .await
            .expect_err("refused"),
    );
    let current = env.manager.group_write_permission(id).await.unwrap();
    assert_eq!(serde_json::to_value(current).unwrap()["held"], true);
    assert_eq!(audits().await, before);

    execute(&env, "DROP TRIGGER fail_reflect").await;
    let mut reapply = session_request(
        "POST",
        "/api/collection/reapply",
        Some(&env.admin_token),
        None,
    );
    reapply.headers_mut().insert(
        "x-banto-expected-saved-revision",
        reply["savedRevision"].as_str().unwrap().parse().unwrap(),
    );
    let (status, _) = session_call(&env.router, reapply).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(writable(&env, "line1.fast.count"), Some(true));
}

/// 実効で書けるタグの外部名。
async fn effective(env: &TestEnv) -> std::collections::BTreeSet<String> {
    let mut conn = env.pool.acquire().await.unwrap();
    let registry = env.manager.registry();
    let ids = crate::write_permission::effective_writable_tags(&mut conn, registry, None)
        .await
        .unwrap();
    sqlx::query_as::<_, (i64, String)>(
        "SELECT t.id,c.name||'.'||g.name||'.'||t.name FROM tags t
         JOIN collection_groups g ON g.id=t.collection_group_id
         JOIN plc_connections c ON c.id=g.plc_connection_id",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap()
    .into_iter()
    .filter(|(id, _)| ids.contains(id))
    .map(|(_, name)| name)
    .collect()
}

/// 一覧は、適用の前後で実際に書けるようになるタグと一致する。確認の後に別の口で同じグループへ
/// タグが足されたら、確認し直す。
#[tokio::test]
async fn newly_writable_tags_match_what_the_apply_opens() {
    let env = test_env().await;
    let in_group = |connection: &str, group: &str, name: &str, address: &str| {
        let mut row = tag(name, address);
        row["connection"] = json!(connection);
        row["group"] = json!(group);
        row
    };
    let mut body = with_slow();
    body["groups"][0]["writable"] = json!(false);
    let gone = tag("gone", "D105");
    body["tags"].as_array_mut().unwrap().push(gone);
    let reply = put(&env, &body).await;
    assert_eq!(
        reply["newlyWritable"],
        json!([newly("line1", "slow", &["aside"])])
    );
    execute(&env, "UPDATE tags SET writable=0 WHERE name='other'").await;
    execute(
        &env,
        "INSERT INTO tags(name,collection_group_id,address,data_type,enabled,tag_kind,expression)
         SELECT 'sum',id,'','f64',0,'computed','1 + 1' FROM collection_groups WHERE name='fast'",
    )
    .await;

    // `fast` を開き、`gone` を消し、`slow` にタグを、`line2` に新しいグループを足す。
    let mut line2 = body["connections"][0].clone();
    line2["name"] = json!("line2");
    body["connections"].as_array_mut().unwrap().push(line2);
    body["groups"][0]["writable"] = json!(true);
    for (name, writable) in [("open", true), ("shut", false)] {
        let mut row = group(name, writable);
        row["connection"] = json!("line2");
        body["groups"].as_array_mut().unwrap().push(row);
    }
    body["tags"] = json!([
        tag("count", "D110"),
        tag("other", "D101"),
        in_group("line1", "slow", "aside", "D111"),
        in_group("line1", "slow", "extra", "D112"),
        in_group("line2", "open", "first", "D113"),
        in_group("line2", "shut", "second", "D114"),
    ]);
    body["wordBlocks"] = json!([]);
    body["prune"] = json!(true);
    let expected = |fast: &[&str]| {
        json!([
            newly("line1", "fast", fast),
            newly("line1", "slow", &["extra"]),
            newly("line2", "open", &["first"])
        ])
    };
    let (old, shown) = preview(&env, body.clone()).await;
    assert_eq!(shown["newlyWritable"], expected(&["count"]));
    assert_eq!(removed(&shown), [("tag".into(), "gone".into())]);

    let (id, _) = permission_path(&env, "fast").await;
    let manual = json!({"name":"manual","collectionGroupId":id,"address":"D115",
        "dataType":"i16","writeKind":"normal"});
    let (status, reply) = admin_post(&env.router, "/api/tags", &env.admin_token, manual).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    apply(&env, &body, &old, StatusCode::PRECONDITION_FAILED).await;

    let before = effective(&env).await;
    let (etag, shown) = preview(&env, body.clone()).await;
    assert_eq!(shown["newlyWritable"], expected(&["count", "manual"]));
    assert_eq!(shown["heldGroups"], json!([]));
    let saved = apply(&env, &body, &etag, StatusCode::OK).await;
    assert_eq!(saved["newlyWritable"], shown["newlyWritable"]);
    let opened: Vec<String> = effective(&env).await.difference(&before).cloned().collect();
    let listed: Vec<String> = shown["newlyWritable"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| {
            let text = |v: &Value| v.as_str().unwrap().to_owned();
            let prefix = format!("{}.{}", text(&g["connection"]), text(&g["group"]));
            let tags = g["tags"].as_array().unwrap().iter();
            tags.map(|t| format!("{prefix}.{}", text(t)))
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(listed, opened);
    assert_eq!(
        last_audit(&env).await["newlyWritable"],
        json!({"tagCount":4,"writeRoutes":["rest","grpc","mcp"]})
    );

    // 差分ゼロでも欄は出る。増えない適用の監査には残さない。
    let (etag, _) = preview(&env, body.clone()).await;
    let same = apply(&env, &body, &etag, StatusCode::OK).await;
    assert_eq!(same["saved"], false);
    assert_eq!(same["newlyWritable"], json!([]));
    assert_eq!(same["heldGroups"], json!([]));
    body["groups"][0]["periodMs"] = json!(500);
    put(&env, &body).await;
    assert_eq!(last_audit(&env).await.get("newlyWritable"), None);

    // ドライバに書込みの能力が無ければ、許可しても書けない。
    let env = test_env_with_drivers(crate::test_support::drivers_with_read_only_slmp()).await;
    assert_eq!(put(&env, &plain(true)).await["newlyWritable"], json!([]));
}

/// 止まっているグループは `heldGroups` に出る。動き始めるのは、宣言して差分があるときだけ。
#[tokio::test]
async fn held_groups_are_named_until_the_bundle_releases_them() {
    let env = test_env().await;
    put(&env, &with_slow()).await;
    for name in ["fast", "slow"] {
        hold(&env, name).await;
    }
    let mut body = plain(true);
    let mut only_tags = plain(true);
    only_tags["groups"] = json!([]);
    only_tags["tags"] = json!([tag("count", "D102")]);

    // 差分ゼロと、タグだけの宣言では動き始めない。宣言に無い `slow` は出さない。
    let (etag, _) = preview(&env, body.clone()).await;
    let same = apply(&env, &body, &etag, StatusCode::OK).await;
    let saved = put(&env, &only_tags).await;
    for reply in [same, saved] {
        assert_eq!(reply["applied"], false, "{reply}");
        assert_eq!(reply["newlyWritable"], json!([]), "{reply}");
        assert_eq!(reply["heldGroups"], held(&["fast"]), "{reply}");
    }

    body["groups"][0]["periodMs"] = json!(500);
    let (etag, shown) = preview(&env, body.clone()).await;
    let released = json!([newly("line1", "fast", &["count", "other"])]);
    assert_eq!(shown["newlyWritable"], released);
    assert_eq!(shown["heldGroups"], held(&["fast"]));
    let reply = apply(&env, &body, &etag, StatusCode::OK).await;
    assert_eq!(reply["applied"], true, "{reply}");
    assert_eq!(reply["newlyWritable"], released);
    assert_eq!(reply["heldGroups"], json!([]));
    assert_eq!(writable(&env, "line1.fast.count"), Some(true));
    assert_eq!(writable(&env, "line1.slow.aside"), Some(false));
}

/// 止まっているグループを宣言せずにタグを足すと、そのタグは一覧に出るが、停止は解けず書けない。
#[tokio::test]
async fn a_tag_added_to_a_held_group_is_listed_but_stays_unwritable() {
    let env = test_env().await;
    put(&env, &with_slow()).await;
    hold(&env, "fast").await;
    let mut body = plain(true);
    body["connections"] = json!([]);
    body["groups"] = json!([]);
    body["tags"] = json!([tag("added", "D106")]);
    let added = json!([newly("line1", "fast", &["added"])]);

    let (etag, shown) = preview(&env, body.clone()).await;
    assert_eq!(shown["newlyWritable"], added);
    assert_eq!(shown["heldGroups"], held(&["fast"]));
    let reply = apply(&env, &body, &etag, StatusCode::OK).await;
    assert_eq!(reply["newlyWritable"], added);
    assert_eq!(reply["heldGroups"], held(&["fast"]));
    assert_eq!(reply["saved"], true, "{reply}");
    assert_eq!(reply["applied"], false, "{reply}");
    assert_eq!(reply["appliedRevision"], reply["savedRevision"], "{reply}");
    assert!(
        !reply["blockers"]
            .as_array()
            .unwrap()
            .contains(&json!("reflectionPending")),
        "{reply}"
    );
    assert_eq!(writable(&env, "line1.fast.added"), Some(false));

    let (_, same) = preview(&env, body).await;
    for field in ["add", "change", "remove", "newlyWritable"] {
        assert_eq!(same[field], json!([]), "{same}");
    }
    assert_eq!(same["heldGroups"], held(&["fast"]));
}

/// 反映に失敗した版で開いた許可は保存済みなので、是正の一覧には出ない。解けていない停止の分は、
/// 差分のある是正で出て、適用すると両方とも書ける。
#[tokio::test]
async fn a_correction_lists_only_what_the_failed_version_has_not_saved() {
    let env = test_env().await;
    let mut body = with_slow();
    body["groups"][0]["writable"] = json!(false);
    put(&env, &body).await;
    hold(&env, "slow").await;

    body["groups"][0]["writable"] = json!(true);
    body["groups"][1]["periodMs"] = json!(500);
    execute(
        &env,
        "CREATE TRIGGER fail_reflect BEFORE DELETE ON hub_config_bundle_pending
         BEGIN SELECT RAISE(ABORT,'fail'); END",
    )
    .await;
    let reply = put(&env, &body).await;
    assert_eq!(reply["applied"], false, "{reply}");
    assert_eq!(reply["blockers"], json!(["reflectionPending"]));
    assert_eq!(
        reply["newlyWritable"],
        json!([
            newly("line1", "fast", &["count", "other"]),
            newly("line1", "slow", &["aside"])
        ])
    );

    let (_, same) = preview(&env, body.clone()).await;
    assert_eq!(same["change"], json!([]), "{same}");
    assert_eq!(same["blockers"], json!(["reflectionPending"]));
    assert_eq!(same["applied"], false, "{same}");
    assert_eq!(same["newlyWritable"], json!([]), "{same}");
    assert_eq!(same["heldGroups"], held(&["slow"]));

    execute(&env, "DROP TRIGGER fail_reflect").await;
    body["groups"][0]["periodMs"] = json!(500);
    let correction = json!({"expectedSavedRevision":reply["savedRevision"],
        "reason":"周期を修正","configuration":body});
    let (etag, shown) = recovery::check_reply(&env, &correction).await;
    let released = json!([newly("line1", "slow", &["aside"])]);
    assert_eq!(shown["newlyWritable"], released);
    assert_eq!(shown["heldGroups"], held(&["slow"]));
    let reply = recovery::correct(&env, &correction, &etag, StatusCode::OK).await;
    assert_eq!(reply["applied"], true, "{reply}");
    assert_eq!(reply["newlyWritable"], released);
    assert_eq!(reply["heldGroups"], json!([]));
    for name in ["line1.fast.count", "line1.fast.other", "line1.slow.aside"] {
        assert_eq!(writable(&env, name), Some(true), "{name}");
    }
}
