//! #1668(docs/hub/write-together-design.md): 1 回の要求で書く口の関門・結果・監査。機器は
//! 順番書きの試験と同じ偽のもので、書く番地を読んでから書く。`may_write` の前後の区別は broker の
//! 単体試験、フレームの数は host の試験にある。

use std::time::Duration;

use banto_driver_api::{DeviceError, ItemError, TogetherWrite, Value};
use tokio::sync::oneshot;

use super::sequence_tests::{
    bit, canonical, env_with, num, Env, Interruption, GO, HIGH, LOW, STATE,
};
use super::together::{
    execute_write_together, TogetherReport, TogetherRequest, TogetherResult, MAX_WRITE_TOGETHER,
};
use super::{ExternalChannel, RequestedValue, WriteDeps, WriteMeta};
use crate::controller::CollectionController;
use crate::test_support::FakePlcDriver;

type Write = (String, Option<RequestedValue>);

async fn env() -> Env {
    env_with(FakePlcDriver::new("modbus-tcp").with_write_together()).await
}

fn pair() -> Vec<Write> {
    vec![num(HIGH, 1.0), bit(GO, true)]
}

async fn run(env: &Env, writes: Vec<Write>) -> TogetherReport {
    let deps = WriteDeps {
        manager: &env.manager,
        collection_controller: env.controller.as_ref(),
        write_audit: &env.write_audit,
        write_control: &env.write_control,
    };
    let meta = WriteMeta::parse(Some("job-1".into()), Some("山田".into())).unwrap();
    let request = TogetherRequest::new(writes).unwrap();
    execute_write_together(&deps, &env.key, ExternalChannel::Rest, request, &meta).await
}

/// 偽の機器が読んだ番地。
fn reads() -> Vec<String> {
    ["40011", "40010.3"]
        .map(|a| format!("R:{}", canonical(a)))
        .into()
}

/// 書いた回数(1 回の呼び出しで全件)。
fn write_calls(env: &Env) -> Vec<String> {
    let mut calls = env.calls();
    calls.retain(|call| call.starts_with("W:"));
    calls
}

fn whole_write() -> Vec<String> {
    vec![format!("W:{},{}", canonical("40011"), canonical("40010.3"))]
}

async fn results(env: &Env) -> Vec<(String, String)> {
    let rows = env.rows().await;
    assert!(rows.iter().all(|r| r.3.as_deref() == Some("job-1")));
    assert!(rows.iter().all(|r| r.4.as_deref() == Some("山田")));
    rows.into_iter()
        .map(|r| (r.1, r.2.unwrap_or_default()))
        .collect()
}

#[test]
fn the_request_shape_is_checked_first() {
    let error = |writes| TogetherRequest::new(writes).unwrap_err().error;
    let many = |n: usize| (0..n).map(|i| num(&format!("t{i}"), 0.0)).collect();
    assert_eq!(error(vec![]), "invalid_write_together");
    assert_eq!(
        error(many(MAX_WRITE_TOGETHER + 1)),
        "invalid_write_together"
    );
    assert!(TogetherRequest::new(many(MAX_WRITE_TOGETHER)).is_ok());
    assert_eq!(
        error(vec![num(HIGH, 1.0), num(HIGH, 2.0)]),
        "duplicate_tag_in_batch"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_completed_write_is_one_call_and_audits_every_item() {
    let env = env().await;
    let report = run(&env, pair()).await;
    assert_eq!(report.outcome, TogetherResult::Completed, "{report:?}");
    assert_eq!((report.error, &report.detail), (None, &None));
    let tags: Vec<_> = report.writes.iter().map(|w| w.tag.as_str()).collect();
    assert_eq!(tags, [HIGH, GO]);
    assert!(report
        .writes
        .iter()
        .all(|w| w.error.is_none() && w.audit_id.is_some()));
    assert_eq!(write_calls(&env), whole_write());
    let ok = ("ok".to_string(), r#"{"target":"plc"}"#.to_string());
    assert_eq!(results(&env).await, [ok.clone(), ok]);
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM hub_write_audit ORDER BY id")
        .fetch_all(&env.pool)
        .await
        .unwrap();
    let reported: Vec<i64> = report.writes.iter().filter_map(|w| w.audit_id).collect();
    assert_eq!(reported, ids);
}

/// 送った後の失敗は、理由によらず全件 `uncertain`。原因の件は決めない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_the_write_is_uncertain_for_every_item() {
    for (failure, code) in [
        (
            Some(ItemError::Device(DeviceError::new(
                0xC051,
                "偽: 断りました",
            ))),
            "plc_error",
        ),
        (
            Some(ItemError::VerificationFailed("偽: 合いません".into())),
            "verification_failed",
        ),
        (
            Some(ItemError::Indeterminate("偽: 不明".into())),
            "write_uncertain",
        ),
        (None, "write_uncertain"),
    ] {
        let env = env().await;
        match &failure {
            Some(error) => env.refuse("40010.3", error.clone()),
            None => env.device.lock().unwrap().lose_write = true,
        }
        let report = run(&env, pair()).await;
        assert_eq!(report.outcome, TogetherResult::Uncertain, "{report:?}");
        assert_eq!(report.error, Some(code));
        let detail = report.detail.clone().unwrap();
        if let Some(error) = &failure {
            assert_eq!(detail, error.to_string());
        }
        assert!(report
            .writes
            .iter()
            .all(|w| w.error.is_none() && w.audit_id.is_some()));
        assert_eq!(write_calls(&env), whole_write(), "never resent");
        let rows = results(&env).await;
        assert_eq!(rows.len(), 2);
        for (result, text) in rows {
            assert_eq!(result, "uncertain");
            assert!(!text.contains("送っていません"), "{text}");
            assert!(text.contains(&detail), "{text}");
        }
    }
}

/// ドライバが送らずに断った: 全体の理由か、件ごとの理由。監査は全件 `failed`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_driver_did_not_send_is_rejected() {
    let blamed = ItemError::Unsupported("偽: 書けない型".into());
    let other = ItemError::Rejected("偽: ほかの件のため".into());
    for (answer, code) in [
        (Some(TogetherWrite::NotOneRequest), Some("not_one_request")),
        (None, Some("write_together_unsupported")),
        (
            Some(TogetherWrite::Rejected(vec![other.clone(), blamed.clone()])),
            None,
        ),
    ] {
        let env = env().await;
        env.device.lock().unwrap().together = Some(answer.clone());
        let report = run(&env, pair()).await;
        assert_eq!(report.outcome, TogetherResult::Rejected, "{report:?}");
        assert_eq!(report.error, code);
        assert_eq!(report.detail.is_some(), code.is_some());
        assert!(report.writes.iter().all(|w| w.audit_id.is_some()));
        if code.is_none() {
            for (entry, error) in report.writes.iter().zip([&other, &blamed]) {
                assert_eq!(entry.error, Some("write_failed"));
                assert_eq!(entry.detail, Some(error.to_string()));
            }
        }
        assert!(env.calls().is_empty());
        let rows = results(&env).await;
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|(result, text)| result == "failed" && text.contains("送っていません: ")));
    }
}

/// 事前の検査で 1 件でも通らなければ、何も送らず、書込みの監査の行も作らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_refused_item_refuses_the_whole_write() {
    for (bad, code, audited) in [
        (num("line.g.absent", 1.0), "not_found", true),
        (num(STATE, 1.0), "not_writable", true),
        (num("line.g.off", 1.0), "tag_disabled", true),
        (bit(LOW, true), "unsupported_value_type", false),
        (num(LOW, 70000.0), "value_out_of_range", false),
        ((LOW.to_string(), None), "unsupported_value_type", false),
    ] {
        let env = env().await;
        let report = run(&env, vec![num(HIGH, 1.0), bad, bit(GO, true)]).await;
        assert_eq!(report.outcome, TogetherResult::Rejected, "{report:?}");
        assert_eq!(report.error, None);
        let errors: Vec<_> = report.writes.iter().map(|w| w.error.unwrap()).collect();
        assert_eq!(errors, ["batch_aborted", code, "batch_aborted"]);
        assert!(report.writes.iter().all(|w| w.audit_id.is_none()));
        assert!(env.calls().is_empty());
        let rows = results(&env).await;
        assert_eq!(rows.len(), usize::from(audited));
        assert!(rows.iter().all(|(result, _)| result == "rejected"));
    }
}

/// 別の接続・内部タグ・対応していない接続・運転していない収集は、監査の行を作らずに断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_that_cannot_be_one_request_is_refused_without_audit() {
    let env = env().await;
    for (other, code) in [
        ("other.g2.far", "connection_mismatch"),
        ("mem.m.memo", "not_plc_backed"),
    ] {
        let report = run(&env, vec![num(HIGH, 1.0), num(other, 1.0)]).await;
        assert_eq!(report.outcome, TogetherResult::Rejected);
        assert_eq!(report.error, Some(code), "{report:?}");
    }
    assert!(env.calls().is_empty() && env.rows().await.is_empty());

    let mut env = env_with(FakePlcDriver::new("modbus-tcp")).await;
    let report = run(&env, pair()).await;
    assert_eq!(report.outcome, TogetherResult::Rejected);
    assert_eq!(report.error, Some("write_together_unsupported"));
    env.controller = Some(CollectionController::new(env.manager.clone()));
    let report = run(&env, pair()).await;
    assert_eq!(report.error, Some("collection_not_running"));
    assert!(env.calls().is_empty() && env.rows().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_off_a_missing_audit_row_and_no_session_send_nothing() {
    let off = env().await;
    off.write_control.disable();
    let report = run(&off, pair()).await;
    assert_eq!(report.outcome, TogetherResult::Rejected);
    assert_eq!(report.error, Some("writes_disabled"));
    let rows = results(&off).await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.0 == "suppressed_disabled"));
    assert!(off.calls().is_empty());

    let full = env().await;
    full.sql(&format!(
        "CREATE TRIGGER no_audit BEFORE INSERT ON hub_write_audit \
         WHEN NEW.external_name_snapshot = '{GO}' BEGIN SELECT RAISE(ABORT, 'full'); END"
    ))
    .await;
    let report = run(&full, pair()).await;
    assert_eq!(report.outcome, TogetherResult::Rejected);
    assert_eq!(report.error, Some("audit_write_failed"));
    let rows = results(&full).await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].0 == "failed" && rows[0].1.contains("送っていません: "));
    assert!(full.calls().is_empty());

    let gone = env().await;
    gone.manager.sessions().stop_and_join(gone.conn_id).await;
    let report = run(&gone, pair()).await;
    assert_eq!(report.outcome, TogetherResult::Rejected);
    assert_eq!(report.error, Some("write_failed"));
    assert_eq!(results(&gone).await.len(), 2);
    assert!(gone.calls().is_empty());
}

/// 設定の適用が、準備の後か、書く前の読取りの応答待ちの間に入ったら書かない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_before_the_write_sends_no_write() {
    for during_read in [false, true] {
        let env = env().await;
        let (reached, resume) = if during_read {
            let (reached_tx, reached) = oneshot::channel();
            let (resume, resume_rx) = oneshot::channel();
            env.device.lock().unwrap().hold_read = Some((reached_tx, resume_rx));
            (reached, resume)
        } else {
            super::test_hooks::pause_after_verify(&format!("api:{:p}", env.manager.as_ref()))
        };
        let change = async {
            tokio::time::timeout(Duration::from_secs(10), reached)
                .await
                .unwrap()
                .unwrap();
            env.sql("UPDATE tags SET address = '40012' WHERE name = 'high'")
                .await;
            env.commit().await;
            resume.send(()).unwrap();
        };
        let (report, ()) = tokio::join!(run(&env, pair()), change);
        assert_eq!(report.outcome, TogetherResult::Rejected, "{report:?}");
        assert_eq!(report.error, Some("write_target_changed"));
        assert_eq!(env.calls(), if during_read { reads() } else { vec![] });
        let rows = results(&env).await;
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|r| r.0 == "failed" && r.1.contains("送っていません: ")));
    }
}

/// 受理の後に受付停止か Hub の終了が始まったら、どの段階でも書かない。書いた後なら、結果は
/// そのまま確定する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interruption_before_the_write_keeps_it_off_the_wire() {
    use Interruption::{Shutdown, Stop, StopAndResume};
    for interruption in [Stop, StopAndResume, Shutdown] {
        for at in ["first audit row", "before the job", "read", "write"] {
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
            let manager = env.manager.as_ref();
            let hook = match at {
                "first audit row" => Some(format!("together-row:{manager:p}")),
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
                tokio::join!(run(&env, pair()), step).0
            } else if at == "read" {
                let address = canonical("40011");
                let hook = Box::new(interrupt);
                env.device.lock().unwrap().on_call.insert(address, hook);
                run(&env, pair()).await
            } else {
                // 読取りで呼ばれた時に、続く書込みで呼ばれるように掛け直す。
                let device = env.device.clone();
                let (reached_tx, reached) = oneshot::channel();
                let (resume, resume_rx) = oneshot::channel();
                device.lock().unwrap().hold_read = Some((reached_tx, resume_rx));
                let step = async {
                    tokio::time::timeout(Duration::from_secs(10), reached)
                        .await
                        .unwrap()
                        .unwrap();
                    let hook = Box::new(interrupt);
                    let address = canonical("40011");
                    device.lock().unwrap().on_call.insert(address, hook);
                    resume.send(()).unwrap();
                };
                tokio::join!(run(&env, pair()), step).0
            };

            let rows = results(&env).await;
            assert_eq!(rows.len(), 2, "{case}");
            if at == "write" {
                assert_eq!(report.outcome, TogetherResult::Completed, "{case}");
                assert!(rows.iter().all(|r| r.0 == "ok"), "{case}");
                continue;
            }
            assert_eq!(
                report.outcome,
                TogetherResult::Rejected,
                "{case}: {report:?}"
            );
            let code = match interruption {
                Shutdown => "shutting_down",
                _ => "writes_disabled",
            };
            assert_eq!(report.error, Some(code), "{case}");
            assert!(report.detail.is_some(), "{case}");
            let calls = if at == "read" { reads() } else { vec![] };
            assert_eq!(env.calls(), calls, "{case}");
            for (result, text) in &rows {
                assert_eq!(result, "failed", "{case}");
                assert!(text.contains("送っていません: "), "{case}: {text}");
            }
            if interruption == StopAndResume {
                let report = run(&env, pair()).await;
                assert_eq!(report.outcome, TogetherResult::Completed, "{case}");
                let device = env.device.lock().unwrap();
                assert_eq!(device.values[&canonical("40010.3")], Value::Bit(true));
            }
        }
    }
}
