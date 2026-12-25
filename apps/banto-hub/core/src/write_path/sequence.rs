//! #1669(docs/hub/write-sequence-design.md): 要求の順に 1 件ずつ書き、失敗したら止める
//! `POST /api/v1/values/sequence` の本体。
//!
//! 関門・監査の行・送る項目の組み立て・結果の分類は、まとめ書き
//! ([`super::execute_write_batch`])と同じ関数を使い、ここには実装しない。ここが持つのは
//! 順番書きだけの規則: 先頭の条件(`only_if`)の解決と、「送っていない」件の区別。要求の形・
//! 全件が同じ 1 つの PLC 接続であること・全件の監査の行を作ってから送ることは、1 回の要求で
//! 書く口([`super::together`])と共用する([`super::group`])。順番と停止そのものは broker の 1 ジョブ
//! (`BrokerHandle::write_sequence`)が守る。受理の後に書込みの受付停止か Hub の終了が始まったら、
//! まだ送っていない件は送らない([`send_gate`])。
//!
//! キーのスコープ(`write:{tag}` と条件のタグの読取り)は、単票・まとめ書きと同じく
//! 口の側([`crate::rest`])が先に確かめる。

use banto_broker::{NotSentReason, SequenceGuard, SequenceItem};

use super::group::{
    build_items, check_writes, insert_rows, not_sent_text, same_connection, send_gate,
    settle_not_sent, settle_row, Refusal, CONNECTION_MISMATCH, NOT_PLC_BACKED,
};
use super::*;

pub use super::group::GroupInvalid as SequenceInvalid;

/// 1 回の要求の `writes` の上限。1 件ずつ送る間、同じ接続の収集も待つので小さくする。
pub const MAX_SEQUENCE_WRITES: usize = 16;

/// 形を確かめた要求。
#[derive(Debug, Clone, PartialEq)]
pub struct SequenceRequest {
    writes: Vec<(String, Option<RequestedValue>)>,
    only_if: Option<(String, RequestedValue)>,
}

impl SequenceRequest {
    /// `None` の値は、数値・真偽値・文字列のどれでもない値。`writes` の分はまとめ書きと
    /// 同じく事前の検査で断る。
    pub fn new(
        writes: Vec<(String, Option<RequestedValue>)>,
        only_if: Option<(String, Option<RequestedValue>)>,
    ) -> Result<Self, SequenceInvalid> {
        check_writes(&writes, MAX_SEQUENCE_WRITES, "invalid_sequence")?;
        let only_if = match only_if {
            None => None,
            Some((tag, Some(value))) => Some((tag, value)),
            Some((_, None)) => {
                return Err(condition_value(&WriteRejection::UnsupportedValueType(None)))
            }
        };
        Ok(Self { writes, only_if })
    }

    pub fn write_tags(&self) -> impl Iterator<Item = &str> {
        self.writes.iter().map(|(tag, _)| tag.as_str())
    }

    pub fn condition_tag(&self) -> Option<&str> {
        self.only_if.as_ref().map(|(tag, _)| tag.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceResult {
    Completed,
    Stopped,
    ConditionNotMet,
    ConditionUnreadable,
    Rejected,
}

impl SequenceResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Stopped => "stopped",
            Self::ConditionNotMet => "condition_not_met",
            Self::ConditionUnreadable => "condition_unreadable",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceState {
    Ok,
    Failed,
    Uncertain,
    NotSent,
}

impl SequenceState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Uncertain => "uncertain",
            Self::NotSent => "not_sent",
        }
    }
}

/// `writes` の 1 件の結果(要求の順)。
#[derive(Debug, Clone, PartialEq)]
pub struct SequenceEntry {
    pub tag: String,
    pub state: SequenceState,
    pub error: Option<&'static str>,
    pub detail: Option<String>,
    pub audit_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SequenceReport {
    pub outcome: SequenceResult,
    /// 全体の理由(1 件だけの理由は、その件の `error` にある)。
    pub error: Option<&'static str>,
    pub detail: Option<String>,
    /// 条件が合わなかったときの、読んだ値。
    pub current: Option<Value>,
    pub writes: Vec<SequenceEntry>,
}

enum GuardError {
    Invalid(SequenceInvalid),
    Refused(Refusal),
}

impl From<WriteRejection> for GuardError {
    fn from(rejection: WriteRejection) -> Self {
        Self::Refused(rejection.into())
    }
}

/// `only_if` の値が合わない。語は書込みの値の誤りと同じ。
fn condition_value(rejection: &WriteRejection) -> SequenceInvalid {
    let detail = rejection
        .detail()
        .unwrap_or_else(|| "値の型が合いません".to_string());
    SequenceInvalid::new(rejection.rest_error_code(), format!("only_if: {detail}"))
}

/// 公開を応答の前に確かめ直すための、解決した条件のタグ。
struct ResolvedGuard {
    tag: String,
    ids: (i64, i64, i64),
    guard: SequenceGuard,
}

/// 順番書きの本体。`Err` は要求の形の誤り(条件の型は catalog を引いて初めて分かる)。
///
/// 途中で future を捨てると監査の確定が止まるので、口は呼び手の切断から切り離して呼ぶ。
pub async fn execute_write_sequence(
    deps: &WriteDeps<'_>,
    ctx: &ApiKeyContext,
    channel: ExternalChannel,
    request: SequenceRequest,
    meta: &WriteMeta,
) -> Result<SequenceReport, SequenceInvalid> {
    let key = (ctx, channel);
    let claim = meta.claim();
    let SequenceRequest { writes, only_if } = request;
    let mut entries: Vec<SequenceEntry> = writes
        .iter()
        .map(|(tag, _)| SequenceEntry {
            tag: tag.clone(),
            state: SequenceState::NotSent,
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
        Err(state) => {
            return Ok(refused(
                entries,
                WriteRejection::CollectionNotRunning(state).into(),
            ))
        }
    };

    // 事前の検査。1 件でも通らなければ、何も書かず書込みの監査の行も作らない。
    let mut fingerprints = HashMap::new();
    let results = prepare_entries(&map, &mut fingerprints, deps, key, mode, &writes, &claim).await;
    if results.iter().any(Result::is_err) {
        for (entry, result) in entries.iter_mut().zip(results) {
            entry.refuse(&result.err().unwrap_or(WriteRejection::BatchAborted));
        }
        return Ok(rejected(entries));
    }
    let prepared: Vec<PreparedWrite> = results.into_iter().flatten().collect();

    let conn = match same_connection(&prepared) {
        Ok(conn) => conn.clone(),
        Err(refusal) => return Ok(refused(entries, refusal)),
    };
    let fingerprint = fingerprints
        .remove(&conn.id)
        .expect("a prepared PLC write has its connection's fingerprint");
    let guard = match only_if {
        None => None,
        Some(condition) => {
            match resolve_guard(deps, &map, mode, condition, conn.id, &fingerprint).await {
                Ok(guard) => Some(guard),
                Err(GuardError::Invalid(invalid)) => return Err(invalid),
                Err(GuardError::Refused(refusal)) => return Ok(refused(entries, refusal)),
            }
        }
    };

    // ここで控えた受付が、送る直前ごとの確認の基準になる(監査の行を作る間の停止も効く)。
    let Some(admission) = deps.write_control.admit() else {
        audit_writes_disabled(deps, key, &prepared, &claim).await;
        return Ok(refused(entries, WriteRejection::WritesDisabled.into()));
    };

    // log-before-write: 全件の行ができるまで何も送らない。
    let ids = entries.iter_mut().map(|entry| &mut entry.audit_id);
    let hook = "sequence-row";
    if let Err(refusal) = insert_rows(deps, key, &prepared, &claim, ids, hook).await {
        return Ok(refuse_audited(deps, entries, &prepared, refusal).await);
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
            return Ok(rejected(entries));
        }
    };

    // T15-4: 新しいセッションは張らない(`super` の doc)。
    let Some(handle) = deps.manager.write_broker_handle_peek(conn.id) else {
        let refusal = no_session_rejection().into();
        return Ok(refuse_audited(deps, entries, &prepared, refusal).await);
    };

    let register_bits: Vec<bool> = items.iter().map(is_holding_register_bit).collect();
    #[cfg(test)]
    test_hooks::after_verify(&format!("api:{:p}", deps.manager)).await;
    let results = handle
        .write_sequence(
            items,
            guard.as_ref().map(|g| g.guard.clone()),
            WriteExpectation {
                target: fingerprint,
                generation: Some(generation),
            },
            send_gate(admission, deps.manager.detached().clone()),
        )
        .await;

    let mut report = summarize(&results);
    // その場読みと同じく、ジョブの間に公開が止まったり同名の別タグになったときは値を返さない。
    if let Some(guard) = &guard {
        let published = deps.manager.published(channel.publication_route());
        if published.get(&guard.tag).map(|t| t.ids) != Some(guard.ids) {
            report.current = None;
        }
    }
    for (((entry, p), result), register_bit) in entries
        .iter_mut()
        .zip(&prepared)
        .zip(&results)
        .zip(register_bits)
    {
        let audit = entry.settle(result, register_bit);
        settle_row(deps, entry.audit_id, p, audit, entry.detail.as_deref()).await;
    }
    report.writes = entries;
    Ok(report)
}

impl SequenceEntry {
    /// 送る前の拒否(状態は `not_sent` のまま、理由だけ付ける)。
    fn refuse(&mut self, rejection: &WriteRejection) {
        self.error = Some(rejection.rest_error_code());
        self.detail = rejection.detail();
    }

    /// broker の答えを写し、監査の結果を返す。
    fn settle(&mut self, result: &SequenceItem, register_bit: bool) -> WriteAuditResult {
        let outcome = match result {
            SequenceItem::Written => Ok(()),
            SequenceItem::Failed(error) => item_outcome(Some(&Err(error.clone()))),
            SequenceItem::Unknown(error) => Err(broker_failure(error, register_bit)),
            SequenceItem::NotSent(reason) => {
                self.detail = Some(not_sent_text(&reason_text(reason)));
                return WriteAuditResult::Failed;
            }
        };
        match outcome {
            Ok(()) => {
                self.state = SequenceState::Ok;
                WriteAuditResult::Ok
            }
            Err(failure) => {
                self.refuse(&failure.rejection);
                self.state = match failure.audit {
                    WriteAuditResult::Failed => SequenceState::Failed,
                    _ => SequenceState::Uncertain,
                };
                failure.audit
            }
        }
    }
}

/// `only_if` を、書込みと同じ公開範囲・同じ接続の、生の値の比較にする。書込み可は求めない。
async fn resolve_guard(
    deps: &WriteDeps<'_>,
    map: &TagMap,
    mode: Option<RunMode>,
    (tag, requested): (String, RequestedValue),
    connection_id: i64,
    fingerprint: &WriteTargetFingerprint,
) -> Result<ResolvedGuard, GuardError> {
    let refused = |error, detail: &str| GuardError::Refused(Refusal::new(error, detail));
    let Some(entry) = map.get(&tag).cloned() else {
        return Err(refused(
            WriteRejection::NotFound.rest_error_code(),
            "only_if のタグがありません",
        ));
    };
    if entry.tag_kind != PLC_TAG_KIND {
        return Err(refused(
            NOT_PLC_BACKED,
            "only_if のタグが PLC のタグではありません",
        ));
    }
    if entry.ids.0 != connection_id {
        return Err(refused(
            CONNECTION_MISMATCH,
            "only_if は writes と同じ PLC 接続のタグにしてください",
        ));
    }
    if !entry.enabled {
        return Err(refused(
            WriteRejection::TagDisabled.rest_error_code(),
            "only_if のタグが無効です",
        ));
    }
    let resolved = ResolvedWrite {
        set: read_write_set(deps.manager, entry.ids.2, mode).await?,
        tag_id: entry.ids.2,
        tag_name: tag,
        entry,
        requested,
    };
    resolved.verify_api_target(map)?;
    if resolved.set.connection_fingerprint().as_ref() != Some(fingerprint) {
        return Err(WriteRejection::WriteTargetChanged(SETTINGS_NOT_APPLIED_DETAIL.into()).into());
    }

    let ResolvedWrite {
        set,
        entry,
        tag_name: tag,
        requested,
        ..
    } = resolved;
    let comparable = match DataType::parse(&entry.data_type) {
        Some(DataType::Bit) => true,
        Some(DataType::U16 | DataType::I16 | DataType::U32 | DataType::I32) => {
            entry.scaling.is_none()
        }
        _ => false,
    };
    if !comparable {
        return Err(GuardError::Invalid(SequenceInvalid::new(
            "unsupported_condition_type",
            "only_if で比べられるのは、bit と、スケーリングの無い 16・32 bit の整数のタグだけです",
        )));
    }
    let invalid = |rejection| GuardError::Invalid(condition_value(&rejection));
    let expected = match convert_value(&entry, requested).map_err(invalid)? {
        ConvertedValue::Numeric(DataType::Bit, value) => Value::Bit(value != 0.0),
        ConvertedValue::Numeric(data_type, value) => {
            validate_numeric_range(data_type, value)
                .map_err(|detail| invalid(WriteRejection::ValueOutOfRange(detail)))?;
            Value::F64(value)
        }
        ConvertedValue::Str(_) => return Err(invalid(WriteRejection::UnsupportedValueType(None))),
    };
    let conn = set.conn.as_ref().expect("a PLC tag has its connection");
    let spec =
        crate::read_path::resolve_plc_address(deps.manager.registry(), conn, &entry, &set.tag_row)
            .map_err(WriteRejection::InvalidAddress)?;
    Ok(ResolvedGuard {
        tag,
        ids: entry.ids,
        guard: SequenceGuard { spec, expected },
    })
}

/// 件ごとの答えから全体の結果を決める(`writes` は空)。全体の理由は、最初に送らなかった
/// 件の理由。
fn summarize(results: &[SequenceItem]) -> SequenceReport {
    let reason = results.iter().find_map(|item| match item {
        SequenceItem::NotSent(reason) => Some(reason),
        _ => None,
    });
    let nothing_sent = matches!(results.first(), Some(SequenceItem::NotSent(_)));
    let outcome = match reason {
        _ if results.iter().all(|i| *i == SequenceItem::Written) => SequenceResult::Completed,
        Some(NotSentReason::GuardMismatch { .. }) => SequenceResult::ConditionNotMet,
        Some(NotSentReason::GuardUnreadable(_)) => SequenceResult::ConditionUnreadable,
        Some(_) if nothing_sent => SequenceResult::Rejected,
        _ => SequenceResult::Stopped,
    };
    let error = match reason {
        Some(NotSentReason::Changed(_)) => Some("write_target_changed"),
        Some(NotSentReason::Broker(_)) => Some("write_failed"),
        Some(NotSentReason::Refused(refusal)) => Some(refusal.code),
        Some(NotSentReason::GuardMismatch { .. } | NotSentReason::GuardUnreadable(_)) => {
            Some(outcome.as_str())
        }
        // 止めた理由は、失敗した件にある。
        Some(NotSentReason::EarlierItem) | None => None,
    };
    SequenceReport {
        outcome,
        error,
        detail: error.and(reason).map(reason_text),
        current: match reason {
            Some(NotSentReason::GuardMismatch { current }) => Some(current.clone()),
            _ => None,
        },
        writes: Vec::new(),
    }
}

fn reason_text(reason: &NotSentReason) -> String {
    match reason {
        NotSentReason::Changed(error) => error.to_string(),
        NotSentReason::Broker(error) => error.to_string(),
        NotSentReason::Refused(refusal) => refusal.detail.clone(),
        NotSentReason::GuardMismatch { .. } => "先頭の条件(only_if)が合いませんでした".into(),
        NotSentReason::GuardUnreadable(error) => {
            format!("先頭の条件(only_if)のタグを読めませんでした: {error}")
        }
        NotSentReason::EarlierItem => "前の件の書込みを確認できなかったため止めました".into(),
    }
}

/// 何も送らなかった結果。理由は件ごとにある。
fn rejected(writes: Vec<SequenceEntry>) -> SequenceReport {
    SequenceReport {
        outcome: SequenceResult::Rejected,
        error: None,
        detail: None,
        current: None,
        writes,
    }
}

/// 何も送らなかった結果。理由は全体にある。
fn refused(writes: Vec<SequenceEntry>, refusal: Refusal) -> SequenceReport {
    SequenceReport {
        error: Some(refusal.error),
        detail: refusal.detail,
        ..rejected(writes)
    }
}

fn audit_ids(entries: &[SequenceEntry]) -> impl Iterator<Item = Option<i64>> + '_ {
    entries.iter().map(|entry| entry.audit_id)
}

/// [`refused`] に加えて、もう作った監査の行を確定する。
async fn refuse_audited(
    deps: &WriteDeps<'_>,
    entries: Vec<SequenceEntry>,
    prepared: &[PreparedWrite],
    refusal: Refusal,
) -> SequenceReport {
    settle_not_sent(deps, audit_ids(&entries), prepared, &refusal).await;
    refused(entries, refusal)
}
