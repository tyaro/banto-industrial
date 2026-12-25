//! #1668(docs/hub/write-together-design.md): 離れた番地を PLC への 1 回の書込み要求で書く
//! `POST /api/v1/values/write-together` の本体。
//!
//! 関門・監査・送る直前の確認は、順番書き([`super::sequence`])と同じ関数を使う
//! ([`super::group`])。ここが持つのは、接続のドライバの対応の有無と、全件で 1 つの結果
//! ([`TogetherResult`])だけ。1 回の要求にまとまるか・ビットの読み書き・読み直しはドライバが、
//! 1 ジョブであることと、書込みの要求を送ったかどうかの区別は broker
//! (`BrokerHandle::write_together`)が持つ。
//!
//! 書込みの要求を送った後に成功と言えなければ、PLC が異常を返したときも `uncertain` にする
//! (一部の点も書かれていないという保証が無いため)。

use banto_broker::{SendBlock, TogetherDoubt, TogetherNotSent, TogetherOutcome};
use banto_driver_api::DriverRegistry;

use super::group::{
    build_items, check_writes, insert_rows, not_sent_text, same_connection, send_gate,
    settle_not_sent, settle_row, Refusal,
};
use super::*;

pub use super::group::GroupInvalid as TogetherInvalid;

/// 1 回の要求の `writes` の上限。実際に 1 回にまとまるかはドライバが決める。
pub const MAX_WRITE_TOGETHER: usize = 64;

const UNSUPPORTED: &str = "write_together_unsupported";

/// `protocol` のドライバが、1 回の要求で書く口に対応しているか。模擬の接続でも接続の種類で
/// 決める(`GET /api/v1/tags` の `write_together` と、この口の関門が使う)。
pub(crate) fn supports_write_together(registry: &DriverRegistry, protocol: &str) -> bool {
    registry
        .get(protocol)
        .is_some_and(|entry| entry.base().descriptor().capabilities.write_together)
}

/// 形を確かめた要求。
#[derive(Debug, Clone, PartialEq)]
pub struct TogetherRequest {
    writes: Vec<(String, Option<RequestedValue>)>,
}

impl TogetherRequest {
    /// `None` の値は、数値・真偽値・文字列のどれでもない値。事前の検査で断る。
    pub fn new(writes: Vec<(String, Option<RequestedValue>)>) -> Result<Self, TogetherInvalid> {
        check_writes(&writes, MAX_WRITE_TOGETHER, "invalid_write_together")?;
        Ok(Self { writes })
    }

    pub fn write_tags(&self) -> impl Iterator<Item = &str> {
        self.writes.iter().map(|(tag, _)| tag.as_str())
    }
}

/// 全件で 1 つの結果。一部だけの成功は無い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TogetherResult {
    Completed,
    /// 書込みの要求を送っていない。
    Rejected,
    /// 送ったが、成功と言えない。
    Uncertain,
}

impl TogetherResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Rejected => "rejected",
            Self::Uncertain => "uncertain",
        }
    }
}

/// `writes` の 1 件(要求の順)。`error` は、断った理由がその件に決まるときだけ。
#[derive(Debug, Clone, PartialEq)]
pub struct TogetherEntry {
    pub tag: String,
    pub error: Option<&'static str>,
    pub detail: Option<String>,
    pub audit_id: Option<i64>,
}

impl TogetherEntry {
    fn refuse(&mut self, rejection: &WriteRejection) {
        self.error = Some(rejection.rest_error_code());
        self.detail = rejection.detail();
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TogetherReport {
    pub outcome: TogetherResult,
    /// 全体の理由(件ごとの理由だけのときは `None`)。
    pub error: Option<&'static str>,
    pub detail: Option<String>,
    pub writes: Vec<TogetherEntry>,
}

/// 本体。途中で future を捨てると監査の確定が止まるので、口は呼び手の切断から切り離して呼ぶ。
pub async fn execute_write_together(
    deps: &WriteDeps<'_>,
    ctx: &ApiKeyContext,
    channel: ExternalChannel,
    request: TogetherRequest,
    meta: &WriteMeta,
) -> TogetherReport {
    let key = (ctx, channel);
    let claim = meta.claim();
    let writes = request.writes;
    let mut entries: Vec<TogetherEntry> = writes
        .iter()
        .map(|(tag, _)| TogetherEntry {
            tag: tag.clone(),
            error: None,
            detail: None,
            audit_id: None,
        })
        .collect();

    let (map, generation, _) = deps
        .manager
        .write_catalog(Some(channel.publication_route()));
    let mode = match running_mode(deps) {
        Ok(mode) => mode,
        Err(state) => return refused(entries, WriteRejection::CollectionNotRunning(state).into()),
    };

    // 事前の検査。1 件でも通らなければ、何も書かず書込みの監査の行も作らない。
    let mut fingerprints = HashMap::new();
    let results = prepare_entries(&map, &mut fingerprints, deps, key, mode, &writes, &claim).await;
    if results.iter().any(Result::is_err) {
        for (entry, result) in entries.iter_mut().zip(results) {
            entry.refuse(&result.err().unwrap_or(WriteRejection::BatchAborted));
        }
        return rejected(entries);
    }
    let prepared: Vec<PreparedWrite> = results.into_iter().flatten().collect();
    let conn = match same_connection(&prepared) {
        Ok(conn) => conn.clone(),
        Err(refusal) => return refused(entries, refusal),
    };
    if !supports_write_together(deps.manager.registry(), &conn.protocol) {
        return refused(entries, unsupported());
    }
    let fingerprint = fingerprints
        .remove(&conn.id)
        .expect("a prepared PLC write has its connection's fingerprint");

    // ここで控えた受付が、送る直前の確認の基準になる(監査の行を作る間の停止も効く)。
    let Some(admission) = deps.write_control.admit() else {
        audit_writes_disabled(deps, key, &prepared, &claim).await;
        return refused(entries, WriteRejection::WritesDisabled.into());
    };
    let ids = entries.iter_mut().map(|entry| &mut entry.audit_id);
    if let Err(refusal) = insert_rows(deps, key, &prepared, &claim, ids, "together-row").await {
        return refuse_audited(deps, entries, &prepared, refusal).await;
    }

    let items = match build_items(deps, &prepared, &conn) {
        Ok(items) => items,
        Err((index, rejection)) => {
            for (other, entry) in entries.iter_mut().enumerate() {
                entry.refuse(if other == index {
                    &rejection
                } else {
                    &WriteRejection::BatchAborted
                });
            }
            let refusal = Refusal::from(rejection);
            settle_not_sent(deps, audit_ids(&entries), &prepared, &refusal).await;
            return rejected(entries);
        }
    };
    // T15-4: 新しいセッションは張らない(`super` の doc)。
    let Some(handle) = deps.manager.write_broker_handle_peek(conn.id) else {
        return refuse_audited(deps, entries, &prepared, no_session_rejection().into()).await;
    };

    #[cfg(test)]
    test_hooks::after_verify(&format!("api:{:p}", deps.manager)).await;
    let outcome = handle
        .write_together(
            items,
            WriteExpectation {
                target: fingerprint,
                generation: Some(generation),
            },
            send_gate(admission, deps.manager.detached().clone()),
        )
        .await;
    settle(deps, entries, &prepared, outcome).await
}

/// broker の答えを応答と監査に写す。監査は応答の前に全件を確定する。
async fn settle(
    deps: &WriteDeps<'_>,
    mut entries: Vec<TogetherEntry>,
    prepared: &[PreparedWrite],
    outcome: TogetherOutcome,
) -> TogetherReport {
    match outcome {
        TogetherOutcome::Written => {
            for (entry, p) in entries.iter().zip(prepared) {
                settle_row(deps, entry.audit_id, p, WriteAuditResult::Ok, None).await;
            }
            TogetherReport {
                outcome: TogetherResult::Completed,
                error: None,
                detail: None,
                writes: entries,
            }
        }
        TogetherOutcome::Uncertain(doubt) => {
            let (error, detail) = doubt_reason(&doubt);
            for (entry, p) in entries.iter().zip(prepared) {
                let result = WriteAuditResult::Uncertain;
                settle_row(deps, entry.audit_id, p, result, Some(&detail)).await;
            }
            TogetherReport {
                outcome: TogetherResult::Uncertain,
                error: Some(error),
                detail: Some(detail),
                writes: entries,
            }
        }
        TogetherOutcome::Rejected(errors) => {
            for ((entry, p), error) in entries.iter_mut().zip(prepared).zip(errors) {
                // どの種類の答えでも、書込みの要求は送っていない。
                entry.refuse(&WriteRejection::WriteFailed(error.to_string()));
                let text = not_sent_text(&error.to_string());
                let result = WriteAuditResult::Failed;
                settle_row(deps, entry.audit_id, p, result, Some(&text)).await;
            }
            rejected(entries)
        }
        TogetherOutcome::NotSent(reason) => {
            refuse_audited(deps, entries, prepared, not_sent_reason(reason)).await
        }
    }
}

fn doubt_reason(doubt: &TogetherDoubt) -> (&'static str, String) {
    match doubt {
        TogetherDoubt::Device(error) => {
            let code = match error {
                ItemError::Device(_) => "plc_error",
                ItemError::VerificationFailed(_) => "verification_failed",
                _ => "write_uncertain",
            };
            (code, error.to_string())
        }
        TogetherDoubt::NoAnswer(error) => ("write_uncertain", error.to_string()),
    }
}

fn not_sent_reason(reason: TogetherNotSent) -> Refusal {
    match reason {
        TogetherNotSent::Blocked(SendBlock::Changed(error)) => {
            WriteRejection::WriteTargetChanged(error.to_string()).into()
        }
        TogetherNotSent::Blocked(SendBlock::Refused(refusal)) => {
            Refusal::new(refusal.code, &refusal.detail)
        }
        TogetherNotSent::Blocked(SendBlock::Broker(error)) => {
            WriteRejection::WriteFailed(error.to_string()).into()
        }
        TogetherNotSent::NotOneRequest => Refusal::new(
            "not_one_request",
            "PLC への 1 回の書込み要求にまとまりません",
        ),
        TogetherNotSent::Unsupported => unsupported(),
    }
}

fn unsupported() -> Refusal {
    Refusal::new(
        UNSUPPORTED,
        "この接続のドライバは、1 回の要求で書くことに対応していません",
    )
}

/// 送らなかった結果。理由は件ごとにある。
fn rejected(writes: Vec<TogetherEntry>) -> TogetherReport {
    TogetherReport {
        outcome: TogetherResult::Rejected,
        error: None,
        detail: None,
        writes,
    }
}

/// 送らなかった結果。理由は全体にある。
fn refused(writes: Vec<TogetherEntry>, refusal: Refusal) -> TogetherReport {
    TogetherReport {
        error: Some(refusal.error),
        detail: refusal.detail,
        ..rejected(writes)
    }
}

fn audit_ids(entries: &[TogetherEntry]) -> impl Iterator<Item = Option<i64>> + '_ {
    entries.iter().map(|entry| entry.audit_id)
}

/// [`refused`] に加えて、もう作った監査の行を確定する。
async fn refuse_audited(
    deps: &WriteDeps<'_>,
    entries: Vec<TogetherEntry>,
    prepared: &[PreparedWrite],
    refusal: Refusal,
) -> TogetherReport {
    settle_not_sent(deps, audit_ids(&entries), prepared, &refusal).await;
    refused(entries, refusal)
}
