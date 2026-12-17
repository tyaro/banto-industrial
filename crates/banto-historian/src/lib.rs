//! banto-historian: ヒストリアンの収集と別の働き（2 段目の締め・直し・片付けと、保持期間の掃除）
//! （docs/product-structure.md §5、docs/historian/historian-archive-design.md、#1554 H1）。
//!
//! 以前は `apps/chronogazer/core` の `archive`・`retention` だった物を、そのまま（動きを変えずに）
//! 移した crate。製品の分け方（ロガー・ヒストリアン・帳票・警報サーバー）で、ヒストリアンが
//! ChronoGazer の外（SCADA Host）でも組み込めるようにする最初の段。
//!
//! ## 持つもの
//!
//! - [`archive`]: 2 段目（締めた日の書き出し）の巡回・直し・退避への片付け。起動時と締める日付の
//!   境が変わるたびに巡回する [`archive::run`]、元を消す代わりに退避へ移す [`archive::prune`]、
//!   握ったフォルダの実装 [`archive::ManagedArchiveDir`]。
//! - [`retention`]: 保持期間の掃除の常駐ループ（日付が変わるたびに 1 回）と、止め方
//!   （abort せず、合図で止めて終わりを待つ。A1 の排他をタスクが持つ [`retention::spawn_holding`]）。
//! - [`events`]: 出来事の正本の DB（#1554 H2）。値とは別に長く残す、専用の SQLite 1 つ。まだ
//!   どこにも配線していない。
//!
//! ## ホストから受けるもの（継ぎ目）
//!
//! この crate は収集サービスも設定 DB も知らない。ホスト（今は chronogazer-core）が次を渡す。
//!
//! - 置き場の持ち主 [`StoreOwner`]: 時系列データの置き場の持ち主（収集サービス）。置き場・書き手が開いている日付・
//!   書き手のロックの下での判定つきの片付けを、この trait の 3 つのメソッドで受ける。
//! - 保持日数の読み口 [`retention::RetentionDays`]: 今の保持日数を読む口（掃除のたびに 1 回）。
//! - 時計 `Arc<dyn banto_tstore::Clock>`（[`archive::run`]・[`retention::run`]・
//!   [`events::EventStore::open`]）。本番は `SystemClock`。
//! - 止める合図（`tokio::sync::watch`）と、排他を持たせる `hold`（[`retention::spawn_holding`]）。
//!
//! ## 依存しないもの
//!
//! Hub（banto-hub・banto-tagclient）、ドライバ（banto-driver-*・banto-plc）、設定 DB（sqlx の
//! 設定のテーブル）、banto の `*-services`・認証。置き場の banto-tstore、書き出しの共通部品の
//! banto-tarchive、握ったフォルダの banto-safe-root、プロセス間の排他の banto-instance-lock だけを
//! 使う。sqlx は出来事の正本（[`events`]）のためだけに使う。

use std::future::Future;

use banto_tstore::{DataFileInfo, DataPlace, LocalDate, PruneAction, PruneReport, TstoreError};

pub mod archive;
pub mod events;
pub mod retention;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

/// 時系列データの置き場の持ち主（ホストの収集サービス）。書き手（`banto_tstore::TsWriter`）を
/// 持つのはホストなので、書き手との間合いはホスト側が守る。この crate が頼る約束は次のとおり。
///
/// # 実装側が守る契約
///
/// - [`prune_data_files_checked_as`](Self::prune_data_files_checked_as) は、**判定（`may_delete`）と
///   片付けを、書き手のロックの下で続けて**行う。判定してから片付けるまでの間に書き手が
///   そのファイルを開けない。
/// - 書き手が今開いている日付と、未書き込みの行がある日付は、`may_delete` が真でも**候補にしない**。
/// - 書き手が無いとき（収集が走っていない）は、その間に書き手ができないようにして（ゲートを
///   取る等）、置き場（[`DataPlace`]）で直に同じ片付けを行う。
/// - [`pinned_data_dates`](Self::pinned_data_dates) は書き手が開いている日付と未書き込みの行がある
///   日付を返す（走っていなければ空）。**返った後は古くなりうる**ので、目安にだけ使う。確定の
///   判定は [`prune_data_files_checked_as`](Self::prune_data_files_checked_as) の中で再度行われる。
pub trait StoreOwner: Clone + Send + Sync + 'static {
    /// tstore の置き場。起動時に解決した値で、実行中に設定を変えても再起動まで変わらない。
    fn data_place(&self) -> DataPlace;

    /// 書き手が今開いている日付と未書き込みの行がある日付（締めない日付）。走っていなければ空。
    fn pinned_data_dates(&self) -> impl Future<Output = Vec<LocalDate>> + Send;

    /// 保持期間を過ぎたデータファイルのうち、`may_delete` が真を返したものだけを `action` で
    /// 片付ける（消す、または退避へ移す）。契約は型の doc のとおり。
    fn prune_data_files_checked_as<F, Fut>(
        &self,
        retention_days: u32,
        today: LocalDate,
        action: &PruneAction,
        may_delete: F,
    ) -> impl Future<Output = Result<PruneReport, TstoreError>> + Send
    where
        F: FnMut(DataFileInfo) -> Fut + Send,
        Fut: Future<Output = bool> + Send;
}
