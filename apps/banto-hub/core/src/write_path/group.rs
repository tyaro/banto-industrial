//! 1 つの PLC 接続へのひと組の書込みの、順番書き([`super::sequence`])と 1 回の要求で書く口
//! ([`super::together`])が共用する部分: 要求の形、同じ接続であること、全件の監査の行、
//! 送る直前の確認。

use std::sync::Arc;

use banto_broker::{SendGate, SendRefusal};

use super::*;
use crate::detached::DetachedTasks;
use crate::write_control::WriteAdmission;

pub(super) const NOT_PLC_BACKED: &str = "not_plc_backed";
pub(super) const CONNECTION_MISMATCH: &str = "connection_mismatch";
const SHUTTING_DOWN: &str = "shutting_down";

/// 要求の形の誤り(REST: 422)。監査に残さず、何も送らない。
#[derive(Debug, Clone, PartialEq)]
pub struct GroupInvalid {
    pub error: &'static str,
    pub detail: String,
}

impl GroupInvalid {
    pub(super) fn new(error: &'static str, detail: impl Into<String>) -> Self {
        Self {
            error,
            detail: detail.into(),
        }
    }
}

/// 件数が 1〜`max` で、同じタグの重複が無いこと。`error` は件数の誤りのコード。
pub(super) fn check_writes(
    writes: &[(String, Option<RequestedValue>)],
    max: usize,
    error: &'static str,
) -> Result<(), GroupInvalid> {
    if writes.is_empty() || writes.len() > max {
        return Err(GroupInvalid::new(
            error,
            format!("writes は 1〜{max} 件にしてください"),
        ));
    }
    for (index, (tag, _)) in writes.iter().enumerate() {
        if writes[..index].iter().any(|(earlier, _)| earlier == tag) {
            return Err(GroupInvalid::new(
                "duplicate_tag_in_batch",
                format!("writes の中でタグ '{tag}' が重複しています"),
            ));
        }
    }
    Ok(())
}

/// 何も送らずに断る、全体の理由。
pub(super) struct Refusal {
    pub(super) error: &'static str,
    pub(super) detail: Option<String>,
}

impl Refusal {
    pub(super) fn new(error: &'static str, detail: &str) -> Self {
        Self {
            error,
            detail: Some(detail.to_string()),
        }
    }

    /// 監査の `detail` に書く理由。
    fn text(&self) -> &str {
        self.detail.as_deref().unwrap_or(self.error)
    }
}

impl From<WriteRejection> for Refusal {
    fn from(rejection: WriteRejection) -> Self {
        Self {
            error: rejection.rest_error_code(),
            detail: rejection.detail(),
        }
    }
}

/// 全件が PLC タグで、同じ接続であること。
pub(super) fn same_connection(
    prepared: &[PreparedWrite],
) -> Result<&banto_tags::PlcConnection, Refusal> {
    let mut first: Option<&banto_tags::PlcConnection> = None;
    for p in prepared {
        let Some(conn) = &p.conn else {
            return Err(Refusal::new(
                NOT_PLC_BACKED,
                &format!("'{}' は PLC のタグではありません", p.tag_name),
            ));
        };
        if first.get_or_insert(conn).id != conn.id {
            return Err(Refusal::new(
                CONNECTION_MISMATCH,
                "writes は全部、同じ 1 つの PLC 接続のタグにしてください",
            ));
        }
    }
    Ok(first.expect("check_writes requires at least one write"))
}

/// log-before-write: 全件の監査の行を作る。`ids` は作れた分だけ埋まるので、`Err` なら呼び手が
/// [`settle_not_sent`] で確定する。`_hook` は試験が 1 行ごとに止める所の名前。
pub(super) async fn insert_rows<'a>(
    deps: &WriteDeps<'_>,
    key: (&ApiKeyContext, ExternalChannel),
    prepared: &[PreparedWrite],
    claim: &AuditClaim,
    ids: impl Iterator<Item = &'a mut Option<i64>>,
    _hook: &str,
) -> Result<(), Refusal> {
    for (audit_id, p) in ids.zip(prepared) {
        let row = p.audit_row(key, WriteAuditResult::Ok, claim);
        match deps.write_audit.insert_pending(&row).await {
            Ok(id) => {
                *audit_id = Some(id);
                #[cfg(test)]
                test_hooks::after_verify(&format!("{_hook}:{:p}", deps.manager)).await;
            }
            Err(err) => {
                eprintln!("banto-hub: 書き込み監査(log-before-write、ひと組の書込み)の記録に失敗しました: {err}");
                return Err(Refusal::new(
                    WriteRejection::AuditWriteFailed.rest_error_code(),
                    "監査の行を作れませんでした",
                ));
            }
        }
    }
    Ok(())
}

/// broker へ渡す項目。`Err` は作れなかった件の位置と理由。
pub(super) fn build_items(
    deps: &WriteDeps<'_>,
    prepared: &[PreparedWrite],
    conn: &banto_tags::PlcConnection,
) -> Result<Vec<WriteItem>, (usize, WriteRejection)> {
    let registry = deps.manager.registry();
    prepared
        .iter()
        .enumerate()
        .map(|(index, p)| p.build_item(registry, conn).map_err(|e| (index, e)))
        .collect()
}

/// 送る直前の確認: 控えた受付が続いていて、Hub の終了が始まっていないこと。
pub(super) fn send_gate(admission: WriteAdmission, detached: DetachedTasks) -> SendGate {
    Arc::new(move || {
        if !admission.is_current() {
            return Err(SendRefusal {
                code: WriteRejection::WritesDisabled.rest_error_code(),
                detail: "書込みの受付が停止されました".into(),
            });
        }
        if detached.is_closed() {
            return Err(SendRefusal {
                code: SHUTTING_DOWN,
                detail: "Hub の終了が始まりました".into(),
            });
        }
        Ok(())
    })
}

pub(super) fn not_sent_text(reason: &str) -> String {
    format!("送っていません: {reason}")
}

/// 送らなかった全件の監査の行を `failed` で確定する。
pub(super) async fn settle_not_sent(
    deps: &WriteDeps<'_>,
    ids: impl Iterator<Item = Option<i64>>,
    prepared: &[PreparedWrite],
    refusal: &Refusal,
) {
    let text = not_sent_text(refusal.text());
    for (audit_id, p) in ids.zip(prepared) {
        settle_row(deps, audit_id, p, WriteAuditResult::Failed, Some(&text)).await;
    }
}

/// 監査の行を確定する。行が無い件(作れなかった後)は何もしない。
pub(super) async fn settle_row(
    deps: &WriteDeps<'_>,
    audit_id: Option<i64>,
    p: &PreparedWrite,
    result: WriteAuditResult,
    failure: Option<&str>,
) {
    let Some(audit_id) = audit_id else { return };
    let detail = write_target_detail(p.target, failure);
    if let Err(err) = deps
        .write_audit
        .set_result(audit_id, result, detail.as_deref())
        .await
    {
        eprintln!("banto-hub: 書き込み監査の確定(ひと組の書込み)に失敗しました: {err}");
    }
}
