//! グループの書込みの許可の切り替えと書込みの関門（docs/simple-tag-setup-design.md §8 の
//! 2・3・13）。PLC に届いたかは、応答でなく偽の機器の記録で確かめる。

use std::future::Future;
use std::time::Duration;

use tokio::sync::oneshot;

use super::sequence::{execute_write_sequence, SequenceRequest, SequenceResult, SequenceState};
use super::sequence_tests::{canonical, env, env_with, num, Env, HIGH, LOW};
use super::together::{execute_write_together, TogetherRequest, TogetherResult};
use super::{
    admin_write_target, catalog_entry_by_id, execute_write, execute_write_batch, ExternalChannel,
    RequestedValue, WriteDeps, WriteMeta, WriteOutcome, WritePrincipal, WriteRejection,
};
use crate::audit::AuditActor;
use crate::controller::{CollectionController, RunMode};
use crate::hub::group_write::{GroupWritePermission, SwitchError};
use crate::test_support::FakePlcDriver;
use banto_core::BantoError;

const FAR: &str = "other.g2.far";
const MEMO: &str = "mem.m.memo";
const CHANNELS: [ExternalChannel; 3] = [
    ExternalChannel::Rest,
    ExternalChannel::Grpc,
    ExternalChannel::Mcp,
];

fn deps(env: &Env) -> WriteDeps<'_> {
    WriteDeps {
        manager: &env.manager,
        collection_controller: env.controller.as_ref(),
        write_audit: &env.write_audit,
        write_control: &env.write_control,
    }
}

/// タグ `name` の（グループ、タグ）の ID。
fn ids(env: &Env, name: &str) -> (i64, i64) {
    let ids = env.manager.tag_map().get(name).unwrap().ids;
    (ids.1, ids.2)
}

async fn allow(env: &Env, tag: &str, writable: bool) {
    let (shown, _) = env
        .manager
        .set_group_write_for_test(ids(env, tag).0, writable)
        .await
        .unwrap();
    let shown = serde_json::to_value(shown).unwrap();
    assert_eq!(shown["writable"], writable);
    assert_eq!(shown["applied"], true);
}

async fn api(env: &Env, channel: ExternalChannel, tag: &str) -> WriteOutcome {
    execute_write(
        &deps(env),
        WritePrincipal::ApiKey {
            ctx: &env.key,
            channel,
        },
        tag,
        Some(RequestedValue::Num(7.0)),
        &WriteMeta::default(),
    )
    .await
}

async fn admin(env: &Env, tag: &str, target: &str, hook: &str) -> WriteOutcome {
    let actor = AuditActor::account("editor1", 2, None, "editor");
    execute_write(
        &deps(env),
        WritePrincipal::AdminUi {
            actor: &actor,
            expected_target: target,
        },
        tag,
        Some(RequestedValue::Num(7.0)),
        &WriteMeta::parse(Some(hook.into()), None).unwrap(),
    )
    .await
}

fn written(env: &Env) -> Vec<String> {
    let mut calls = env.calls();
    calls.retain(|call| call.starts_with("W:"));
    calls
}

fn wire(address: &str) -> String {
    format!("W:{}", canonical(address))
}

/// `reached` を待ってから `change` を行い、書込みを続けさせる。
async fn during(
    (reached, resume): (oneshot::Receiver<()>, oneshot::Sender<()>),
    change: impl Future<Output = ()>,
) {
    tokio::time::timeout(Duration::from_secs(10), reached)
        .await
        .unwrap()
        .unwrap();
    change.await;
    resume.send(()).unwrap();
}

fn pause(env: &Env) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    super::test_hooks::pause_after_verify(&format!("api:{:p}", env.manager.as_ref()))
}

/// 受入 2: 切り替えの成功の後は、REST・gRPC・MCP・管理画面・まとめ書き・順番書き・1 回の要求で
/// 書く口・Hub の中のタグの全部が断り、何も届かない。戻すと書ける。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_2_every_write_path_refuses_a_group_that_is_off() {
    let env = env_with(FakePlcDriver::new("modbus-tcp").with_write_together()).await;
    let shown = admin_write_target(&deps(&env), ids(&env, HIGH).1)
        .await
        .unwrap();
    assert!(shown.writable);
    allow(&env, HIGH, false).await;
    allow(&env, MEMO, false).await;

    for channel in CHANNELS {
        for tag in [HIGH, MEMO] {
            let outcome = api(&env, channel, tag).await;
            assert!(
                matches!(outcome.result, Err(WriteRejection::NotWritable)),
                "{tag}: {:?}",
                outcome.result
            );
        }
        let batch = execute_write_batch(&deps(&env), &env.key, channel, vec![num(HIGH, 1.0)]).await;
        assert!(matches!(batch[0].result, Err(WriteRejection::NotWritable)));
    }
    let meta = WriteMeta::default();
    let pair = || vec![num(HIGH, 1.0), num(LOW, 2.0)];
    let request = SequenceRequest::new(pair(), None).unwrap();
    let report =
        execute_write_sequence(&deps(&env), &env.key, ExternalChannel::Rest, request, &meta)
            .await
            .unwrap();
    assert_eq!(report.outcome, SequenceResult::Rejected);
    let request = TogetherRequest::new(pair()).unwrap();
    let report =
        execute_write_together(&deps(&env), &env.key, ExternalChannel::Rest, request, &meta).await;
    assert_eq!(report.outcome, TogetherResult::Rejected);
    let now = admin_write_target(&deps(&env), ids(&env, HIGH).1)
        .await
        .unwrap();
    assert_eq!((now.writable, now.reason), (false, Some("not_writable")));
    for target in [&shown.target, &now.target] {
        assert!(admin(&env, HIGH, target, "a2-off").await.result.is_err());
    }
    assert_eq!(written(&env), Vec::<String>::new());

    allow(&env, HIGH, true).await;
    allow(&env, MEMO, true).await;
    for channel in CHANNELS {
        api(&env, channel, HIGH).await.result.unwrap();
        api(&env, channel, MEMO).await.result.unwrap();
    }
    assert_eq!(written(&env), vec![wire("40011"); 3]);
}

/// 受入 3: 受け付けて監査の行まで作った後・送る前にオフにしたら送らない（1 件・まとめ書き・
/// 管理画面・Hub の中のタグ）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_3_a_waiting_write_is_not_sent_after_the_switch() {
    let env = env().await;
    let (outcome, ()) = tokio::join!(
        api(&env, ExternalChannel::Rest, HIGH),
        during(pause(&env), allow(&env, HIGH, false))
    );
    assert!(matches!(
        outcome.result,
        Err(WriteRejection::WriteTargetChanged(_))
    ));
    allow(&env, HIGH, true).await;

    let deps_ = deps(&env);
    let (batch, ()) = tokio::join!(
        execute_write_batch(
            &deps_,
            &env.key,
            ExternalChannel::Rest,
            vec![num(HIGH, 1.0), num(LOW, 2.0)],
        ),
        during(pause(&env), allow(&env, HIGH, false))
    );
    assert!(batch.iter().all(|entry| entry.result.is_err()), "{batch:?}");
    allow(&env, HIGH, true).await;

    for (tag, hook) in [(HIGH, "a3-plc"), (MEMO, "a3-memo")] {
        let target = admin_write_target(&deps(&env), ids(&env, tag).1)
            .await
            .unwrap()
            .target;
        let (outcome, ()) = tokio::join!(
            admin(&env, tag, &target, hook),
            during(
                super::test_hooks::pause_after_verify(hook),
                allow(&env, tag, false)
            )
        );
        assert!(
            matches!(outcome.result, Err(WriteRejection::WriteTargetChanged(_))),
            "{tag}: {:?}",
            outcome.result
        );
        allow(&env, tag, true).await;
    }
    assert_eq!(written(&env), Vec::<String>::new());
}

/// 受入 3: 順番書きの 1 件目を送った後にオフにしたら、2 件目からは送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_3_the_rest_of_a_running_sequence_is_not_sent() {
    let env = env().await;
    let (manager, group) = (env.manager.clone(), ids(&env, HIGH).0);
    // 偽の機器が 1 件目の書込みを受けた所で、切り替えが終わるまで待たせる。
    env.device.lock().unwrap().on_call.insert(
        canonical("40011"),
        Box::new(move || {
            let runtime = tokio::runtime::Handle::current();
            std::thread::spawn(move || {
                runtime
                    .block_on(manager.set_group_write_for_test(group, false))
                    .unwrap();
            })
            .join()
            .unwrap();
        }),
    );
    let request = SequenceRequest::new(vec![num(HIGH, 1.0), num(LOW, 2.0)], None).unwrap();
    let report = execute_write_sequence(
        &deps(&env),
        &env.key,
        ExternalChannel::Rest,
        request,
        &WriteMeta::default(),
    )
    .await
    .unwrap();
    assert_eq!(report.outcome, SequenceResult::Stopped, "{report:?}");
    let states: Vec<_> = report.writes.iter().map(|w| w.state).collect();
    assert_eq!(states, [SequenceState::Ok, SequenceState::NotSent]);
    assert_eq!(written(&env), [wire("40011")]);
}

/// 受入 13: 確定の結果が分からない失敗では成功を返さず、待機中の書込みも新しい書込みも
/// 送らない。設定の反映で catalog を作り直しても解けない。同じ口でもう一度決めると解ける。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_13_a_failed_switch_keeps_the_group_closed() {
    for writable in [false, true] {
        let env = env().await;
        allow(&env, HIGH, !writable).await;
        let (group, tag) = ids(&env, HIGH);
        let fail = async || {
            env.manager.fail_next_permission_for_test();
            let result = env.manager.set_group_write_for_test(group, writable).await;
            assert!(matches!(result, Err(SwitchError::NotApplied)), "{result:?}");
        };
        if writable {
            fail().await;
        } else {
            let (outcome, ()) = tokio::join!(
                api(&env, ExternalChannel::Rest, HIGH),
                during(pause(&env), fail())
            );
            assert!(outcome.result.is_err());
        }
        // 失敗の直後・catalog の作り直しの後・タグを全部よそへ移して戻した後。
        for step in 0..3 {
            if step == 1 {
                env.commit().await;
            }
            if step == 2 {
                let other = ids(&env, FAR).0;
                let moved: Vec<i64> =
                    sqlx::query_scalar("SELECT id FROM tags WHERE collection_group_id = ?")
                        .bind(group)
                        .fetch_all(&env.pool)
                        .await
                        .unwrap();
                for to in [other, group] {
                    for id in &moved {
                        sqlx::query("UPDATE tags SET collection_group_id = ? WHERE id = ?")
                            .bind(to)
                            .bind(id)
                            .execute(&env.pool)
                            .await
                            .unwrap();
                    }
                    env.commit().await;
                }
            }
            let shown =
                serde_json::to_value(env.manager.group_write_permission(group).await.unwrap())
                    .unwrap();
            assert_eq!(shown["applied"], false, "{shown}");
            assert!(!catalog_entry_by_id(&env.manager, tag).unwrap().writable);
            assert!(api(&env, ExternalChannel::Rest, HIGH).await.result.is_err());
        }
        assert_eq!(written(&env), Vec::<String>::new());

        // DB には確定していた。同じ値への変更で、DB の値に戻る。
        let (_, changed) = env
            .manager
            .set_group_write_for_test(group, writable)
            .await
            .unwrap();
        assert!(changed);
        let outcome = api(&env, ExternalChannel::Rest, HIGH).await;
        assert_eq!(outcome.result.is_ok(), writable, "{:?}", outcome.result);
        assert_eq!(written(&env).len(), usize::from(writable));
    }
}

/// 受入 13: 止める前に読んだ確認の値では解けない。最新の内容を読んだ後の切り替え（DB と
/// 同じ値でもよい）だけが解き、監査に残る。DB に確定していない失敗でも同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_13_only_a_fresh_confirmation_releases_a_held_group() {
    let env = env().await;
    let group = ids(&env, HIGH).0;
    let actor = AuditActor::account("testadmin", 1, None, "admin");
    let show = async || {
        serde_json::to_value(env.manager.group_write_permission(group).await.unwrap()).unwrap()
    };
    let put = async |shown: &serde_json::Value, writable: bool| {
        env.manager
            .replace_group_write_permission(
                group,
                serde_json::from_value(serde_json::json!({ "writable": writable })).unwrap(),
                shown["confirmation"].as_str().unwrap(),
                &actor,
            )
            .await
    };
    let audits = async || -> Vec<String> {
        sqlx::query_scalar(
            "SELECT detail FROM audit_log WHERE resource = 'group_write_permission' ORDER BY id",
        )
        .fetch_all(&env.pool)
        .await
        .unwrap()
    };
    let assert_held = async || {
        assert_eq!(show().await["applied"], false);
        assert!(api(&env, ExternalChannel::Rest, HIGH).await.result.is_err());
        assert_eq!(written(&env), Vec::<String>::new());
    };

    // DB が ON の確認の値を取り、OFF にしてから、ON への切り替えを確定の後で失敗させる。
    let before_failure = show().await;
    assert_eq!(before_failure["writable"], true);
    allow(&env, HIGH, false).await;
    env.manager.fail_next_permission_for_test();
    let off = show().await;
    assert!(matches!(
        put(&off, true).await,
        Err(SwitchError::NotApplied)
    ));
    for writable in [true, false] {
        let result = put(&before_failure, writable).await;
        assert!(
            matches!(result, Err(SwitchError::Banto(BantoError::Conflict { .. }))),
            "{result:?}"
        );
        assert_held().await;
    }

    // 解除の確定に失敗したら、止めたまま。前に読んだ値は使えなくなる。
    let held = show().await;
    let count = audits().await.len();
    env.manager.roll_back_next_permission_for_test();
    assert!(matches!(
        put(&held, true).await,
        Err(SwitchError::NotApplied)
    ));
    assert!(put(&held, true).await.is_err());
    assert_eq!(audits().await.len(), count);
    assert_held().await;

    assert!(put(&show().await, true).await.unwrap().1);
    let after = audits().await;
    assert_eq!(after.len(), count + 1);
    let detail: serde_json::Value = serde_json::from_str(after.last().unwrap()).unwrap();
    assert_eq!(detail["held"], true);
    assert_eq!(
        detail["before"],
        serde_json::json!({"writable": true, "writableTagCount": 0})
    );
    assert_eq!(detail["after"]["writable"], true);
    assert_ne!(detail["after"]["writableTagCount"], 0);
    api(&env, ExternalChannel::Rest, HIGH).await.result.unwrap();

    // DB に確定していない側の失敗。
    env.manager.roll_back_next_permission_for_test();
    let on = show().await;
    assert!(matches!(
        put(&on, false).await,
        Err(SwitchError::NotApplied)
    ));
    let held = show().await;
    assert_eq!(
        (&held["writable"], &held["applied"]),
        (&true.into(), &false.into())
    );
    assert!(api(&env, ExternalChannel::Rest, HIGH).await.result.is_err());
    assert_eq!(written(&env).len(), 1);
    assert!(put(&held, true).await.unwrap().1);
    api(&env, ExternalChannel::Rest, HIGH).await.result.unwrap();
    assert_eq!(written(&env).len(), 2);
}

/// 受入 13: Hub を起動し直して、同じ構成・同じ catalog の版でまた止まっても、前の起動の停止で
/// 読んだ確認の値では解けない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_13_a_confirmation_from_an_earlier_run_does_not_release_a_held_group() {
    let actor = AuditActor::account("testadmin", 1, None, "admin");
    let mut runs = Vec::new();
    // 作り方が同じ 2 つの Hub。止める前の確認の値と catalog の版が同じことも確かめる。
    for _ in 0..2 {
        let env = env().await;
        let group = ids(&env, HIGH).0;
        let show = async || {
            let shown = env.manager.group_write_permission(group).await.unwrap();
            serde_json::to_value(shown).unwrap()["confirmation"].clone()
        };
        let before = show().await;
        env.manager.roll_back_next_permission_for_test();
        let result = env.manager.set_group_write_for_test(group, false).await;
        assert!(matches!(result, Err(SwitchError::NotApplied)), "{result:?}");
        let held = show().await;
        let revision = env.manager.revision();
        runs.push((env, group, (before, revision), held));
    }
    assert_eq!(runs[0].2, runs[1].2);
    let old = runs[0].3.clone();
    let (env, group, _, held) = &runs[1];
    let put = async |confirmation: &serde_json::Value| {
        let request = serde_json::from_value(serde_json::json!({ "writable": true })).unwrap();
        env.manager
            .replace_group_write_permission(*group, request, confirmation.as_str().unwrap(), &actor)
            .await
    };
    let result = put(&old).await;
    assert!(
        matches!(result, Err(SwitchError::Banto(BantoError::Conflict { .. }))),
        "{result:?}"
    );
    assert!(api(env, ExternalChannel::Rest, HIGH).await.result.is_err());
    assert_eq!(written(env), Vec::<String>::new());
    assert!(put(held).await.unwrap().1);
    api(env, ExternalChannel::Rest, HIGH).await.result.unwrap();
}

/// 停止の識別の乱数を取れないと、止まったまま解除できない。取り直せた後は、その後に読んだ値
/// でだけ解ける。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_13_a_held_group_without_a_nonce_is_released_only_after_one_is_made() {
    let env = env().await;
    let group = ids(&env, HIGH).0;
    let actor = AuditActor::account("testadmin", 1, None, "admin");
    let show = async || {
        let shown = env.manager.group_write_permission(group).await.unwrap();
        serde_json::to_value(shown).unwrap()["confirmation"].clone()
    };
    let put = async |confirmation: &serde_json::Value, writable: bool| {
        let request = serde_json::from_value(serde_json::json!({ "writable": writable })).unwrap();
        env.manager
            .replace_group_write_permission(group, request, confirmation.as_str().unwrap(), &actor)
            .await
    };
    let refused = async |confirmation: &serde_json::Value| {
        for writable in [true, false] {
            let result = put(confirmation, writable).await;
            assert!(
                matches!(result, Err(SwitchError::Banto(BantoError::Conflict { .. }))),
                "{result:?}"
            );
        }
        assert!(api(&env, ExternalChannel::Rest, HIGH).await.result.is_err());
    };
    env.manager.fail_hold_nonce_for_test(true);
    env.manager.roll_back_next_permission_for_test();
    let result = env.manager.set_group_write_for_test(group, false).await;
    assert!(matches!(result, Err(SwitchError::NotApplied)), "{result:?}");
    let without = show().await;
    refused(&without).await;

    env.manager.fail_hold_nonce_for_test(false);
    refused(&without).await;
    assert_eq!(written(&env), Vec::<String>::new());
    let fresh = show().await;
    assert_ne!(fresh, without);
    assert!(put(&fresh, true).await.unwrap().1);
    api(&env, ExternalChannel::Rest, HIGH).await.result.unwrap();
}

/// 切り替えの前に読んだ構成を後から反映しても（失敗した適用の巻き戻しも同じ形）、許可は
/// 戻らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_snapshot_does_not_bring_the_permission_back() {
    let env = env().await;
    let old = banto_collect::RegistrySnapshot::load(&env.pool)
        .await
        .unwrap();
    allow(&env, HIGH, false).await;
    env.manager.commit_catalog(&old).await.unwrap();
    assert!(!env.manager.tag_map().get(HIGH).unwrap().writable);
    assert!(env.manager.tag_map().get(FAR).unwrap().writable);
    assert!(api(&env, ExternalChannel::Rest, HIGH).await.result.is_err());
    assert_eq!(written(&env), Vec::<String>::new());
}

/// 同じ値への切り替えは何も変えず、待機中の書込みも取り消さない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setting_the_same_value_changes_nothing() {
    let env = env().await;
    let (group, revision) = (ids(&env, HIGH).0, env.manager.revision());
    let (outcome, ()) = tokio::join!(
        api(&env, ExternalChannel::Rest, HIGH),
        during(pause(&env), async {
            let (_, changed) = env
                .manager
                .set_group_write_for_test(group, true)
                .await
                .unwrap();
            assert!(!changed);
        })
    );
    outcome.result.unwrap();
    assert_eq!(env.manager.revision(), revision);
}

/// `tags` に「以前の設定で読み取り専用」の印を付けて反映する。
async fn mark(env: &Env, tags: &[&str]) {
    for tag in tags {
        env.sql(&format!(
            "UPDATE tags SET writable = 0 WHERE id = {}",
            ids(env, tag).1
        ))
        .await;
    }
    env.commit().await;
}

/// 設計 §4.4: 印を外すと、応答の直後の書込みが届く。外していないタグは断る。外す前・印を
/// 付ける前に読んだ構成を後から反映しても、可否は DB の今の値のまま。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cleared_tag_is_written_at_once_and_an_older_snapshot_changes_nothing() {
    let env = env().await;
    let load = async || {
        banto_collect::RegistrySnapshot::load(&env.pool)
            .await
            .unwrap()
    };
    let refused = async |tag: &str| {
        let result = api(&env, ExternalChannel::Rest, tag).await.result;
        assert!(
            matches!(result, Err(WriteRejection::NotWritable)),
            "{tag}: {result:?}"
        );
    };
    let unmarked = load().await;
    mark(&env, &[HIGH, LOW]).await;
    refused(HIGH).await;
    // 印が付く前の構成でも、書けるようには戻らない。
    env.manager.commit_catalog(&unmarked).await.unwrap();
    refused(HIGH).await;
    refused(LOW).await;

    let marked = load().await;
    let (group, high) = ids(&env, HIGH);
    env.manager
        .clear_read_only_for_test(group, high)
        .await
        .unwrap();
    for commit in [false, true] {
        if commit {
            env.manager.commit_catalog(&marked).await.unwrap();
        }
        for channel in CHANNELS {
            api(&env, channel, HIGH).await.result.unwrap();
        }
        let shown = admin_write_target(&deps(&env), high).await.unwrap();
        assert!(shown.writable, "{:?}", shown.reason);
        refused(LOW).await;
    }
    assert_eq!(written(&env), vec![wire("40011"); 6]);
}

/// 印を外す操作の確定の結果が分からなければ、グループを止める。この口では解けず、許可の口で
/// 決め直すと、DB の印のとおりになる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_clear_keeps_the_group_closed_until_the_permission_is_set_again() {
    for stored in [true, false] {
        let env = env().await;
        mark(&env, &[HIGH]).await;
        let (group, high) = ids(&env, HIGH);
        if stored {
            env.manager.fail_next_permission_for_test();
        } else {
            env.manager.roll_back_next_permission_for_test();
        }
        let result = env.manager.clear_read_only_for_test(group, high).await;
        assert!(matches!(result, Err(SwitchError::NotApplied)), "{result:?}");
        let result = env.manager.clear_read_only_for_test(group, high).await;
        assert!(
            matches!(result, Err(SwitchError::Banto(BantoError::Conflict { .. }))),
            "{result:?}"
        );
        env.commit().await;
        for tag in [HIGH, LOW] {
            assert!(api(&env, ExternalChannel::Rest, tag).await.result.is_err());
        }
        assert_eq!(written(&env), Vec::<String>::new());

        allow(&env, HIGH, true).await;
        api(&env, ExternalChannel::Rest, LOW).await.result.unwrap();
        let outcome = api(&env, ExternalChannel::Rest, HIGH).await;
        assert_eq!(outcome.result.is_ok(), stored, "{:?}", outcome.result);
    }
}

async fn permission_audits(env: &Env) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE resource = 'group_write_permission'")
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

/// 収集を始めた後、`statement` を DB に入れて、その反映を失敗させる。
async fn fail_apply(env: &mut Env, statement: &str) {
    let controller = CollectionController::new(env.manager.clone());
    controller.start(RunMode::Configured).await.unwrap();
    env.sql(statement).await;
    env.manager.fail_next_apply_for_test();
    controller
        .commit_catalog_and_apply_live()
        .await
        .unwrap_err();
    env.controller = Some(controller);
}

async fn reapply(env: &Env) {
    let controller = env.controller.as_ref().unwrap();
    controller.commit_catalog_and_apply_live().await.unwrap();
}

/// GET の `applied`。
async fn applied(env: &Env, group: i64) -> bool {
    let shown = env.manager.group_write_permission(group).await.unwrap();
    applied_in(shown)
}

fn applied_in(shown: GroupWritePermission) -> bool {
    serde_json::to_value(shown).unwrap()["applied"] == true
}

/// 番地の変更の反映に失敗したままタグの印を外すと、保存はして `applied` を偽で返す。書込みは
/// 前の番地にも新しい番地にも届かず、反映し直すと新しい番地に届く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clearing_a_mark_on_an_unapplied_address_is_not_reported_as_applied() {
    let mut env = env().await;
    mark(&env, &[HIGH]).await;
    let (group, high) = ids(&env, HIGH);
    fail_apply(
        &mut env,
        &format!("UPDATE tags SET address = '40020' WHERE id = {high}"),
    )
    .await;
    assert_eq!(env.manager.tag_map().get(HIGH).unwrap().address, "40011");
    // 書けないタグの食い違いは見ない。
    assert!(applied(&env, group).await);

    let shown = env
        .manager
        .clear_read_only_for_test(group, high)
        .await
        .unwrap();
    assert!(!applied_in(shown));
    assert!(!applied(&env, group).await);
    for channel in CHANNELS {
        let result = api(&env, channel, HIGH).await.result;
        assert!(
            matches!(result, Err(WriteRejection::WriteTargetChanged(_))),
            "{result:?}"
        );
    }
    assert_eq!(written(&env), Vec::<String>::new());

    reapply(&env).await;
    assert!(applied(&env, group).await);
    api(&env, ExternalChannel::Rest, HIGH).await.result.unwrap();
    assert_eq!(written(&env), [wire("40020")]);
    env.manager.shutdown().await;
}

/// 未反映の新しい書けるタグがある間は、GET も PUT も `applied` を偽で返す。同じ値の PUT は
/// 監査も版も増やさず、止める操作は受ける。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unapplied_new_tag_is_not_reported_as_applied() {
    let mut env = env().await;
    let group = ids(&env, HIGH).0;
    fail_apply(
        &mut env,
        &format!(
            "INSERT INTO tags (name, collection_group_id, address, data_type, writable) \
             VALUES ('fresh', {group}, '40030', 'u16', 1)"
        ),
    )
    .await;
    assert!(env.manager.tag_map().get("line.g.fresh").is_none());
    assert!(!applied(&env, group).await);

    let revision = env.manager.revision();
    let (shown, changed) = env
        .manager
        .set_group_write_for_test(group, true)
        .await
        .unwrap();
    assert!(!applied_in(shown) && !changed);
    assert_eq!(env.manager.revision(), revision);
    assert_eq!(permission_audits(&env).await, 0);

    // 書けるタグが無くなるので、止める操作の結果は反映済み。
    allow(&env, HIGH, false).await;
    assert!(api(&env, ExternalChannel::Rest, HIGH).await.result.is_err());
    let (shown, changed) = env
        .manager
        .set_group_write_for_test(group, true)
        .await
        .unwrap();
    assert!(!applied_in(shown) && changed);
    assert!(!applied(&env, group).await);
    assert_eq!(permission_audits(&env).await, 2);

    reapply(&env).await;
    assert!(applied(&env, group).await);
    api(&env, ExternalChannel::Rest, "line.g.fresh")
        .await
        .result
        .unwrap();
    assert_eq!(written(&env), [wire("40030")]);
    env.manager.shutdown().await;
}
