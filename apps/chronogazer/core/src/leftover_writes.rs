//! 止めた LAN の listener に残った書き込み（#1401、banto の ADR-0035 §5。banto v11.1.0 の
//! admin-template の `leftover_writes.rs` の写し）。
//!
//! `RunningServer::stop_waiting_writes_for` は受け付けた書き込みを打ち切らず、待ちの上限を
//! 過ぎて残っていれば [`RemainingWrites`] を返す。[`crate::server_admin::apply_server_settings`]
//! はそれを LAN の [`crate::engine::ServerSlot`] の中（slot の lock の下）に適用をまたいで
//! 持ち、古い listener の書き込みが走っている間は、新しい構成の listener をその横で起こさない。
//! 終了（[`crate::engine::RunningEngine::shutdown`]）も、プールを閉じる前に同じ上限の中で待つ。

use std::time::Duration;

use banto_server::RemainingWrites;

/// [`LeftoverWrites::audit_detail`] に並べる操作の数の上限（止めた listener 全部を合わせて。
/// 件数そのものは正確に出す）。
const AUDIT_OPERATIONS_MAX: usize = 8;

/// これまでに止めた listener の、終わっていない書き込み。
#[derive(Default, Clone)]
pub struct LeftoverWrites(Vec<RemainingWrites>);

impl LeftoverWrites {
    /// 1 回の停止が残した書き込みを追う。
    pub fn add(&mut self, remaining: RemainingWrites) {
        self.0.push(remaining);
    }

    /// 追っている書き込みが全部終わるまで、全体で最長 `limit` 待ち、終わった listener の
    /// 分を忘れる。何も残っていなければ `true`。
    pub async fn wait(&mut self, limit: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        for remaining in &self.0 {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            remaining.wait(left).await;
        }
        self.prune();
        self.0.is_empty()
    }

    /// 終わった listener の分を忘れる（`wait` は待った後にこれを呼ぶ）。
    pub fn prune(&mut self) {
        self.0.retain(|remaining| !remaining.is_finished());
    }

    /// いま走っている書き込みの数。
    pub fn count(&self) -> usize {
        self.0.iter().map(RemainingWrites::count).sum()
    }

    /// 残した適用の監査の `detail.remainingWrites`: いくつ（正確な合計）と、分かる範囲で
    /// どれ（`METHOD path`）- 追っている listener がいくつあっても全体で
    /// [`AUDIT_OPERATIONS_MAX`] 件まで。
    pub fn audit_detail(&self) -> serde_json::Value {
        let operations: Vec<String> = self
            .0
            .iter()
            .flat_map(RemainingWrites::operations)
            .take(AUDIT_OPERATIONS_MAX)
            .collect();
        serde_json::json!({
            "count": self.count(),
            "operations": operations,
        })
    }
}
